//! Opt-in release measurements. Only the external observer reads resource counters.
use super::*;
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use winit::event_loop::ControlFlow;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Resize,
    Windows,
    Launch,
}

pub(super) fn mode(arg: &str) -> Option<Mode> {
    match arg {
        "--measure-resize" => Some(Mode::Resize),
        "--measure-windows" => Some(Mode::Windows),
        "--measure-launch" => Some(Mode::Launch),
        _ => None,
    }
}

enum Step {
    Open,
    Minimize,
    Restore,
    Resize(PhysicalSize<u32>),
    Sample(&'static str, usize),
    Close,
}

fn plan(mode: Mode) -> VecDeque<Step> {
    use Step::*;
    let mut queue = VecDeque::new();
    if matches!(mode, Mode::Resize) {
        queue.extend([Open, Minimize, Restore]);
        // Ten different client sizes per pass. Every observation has the same area.
        let sizes = [
            (640, 480),
            (1080, 700),
            (740, 410),
            (918, 515),
            (520, 350),
            (960, 640),
            (636, 610),
            (800, 450),
            (1170, 680),
            (INITIAL.width, INITIAL.height),
        ];
        for batch in 0..=20 {
            for _ in 0..5 {
                queue.extend(sizes.map(|(w, h)| Resize(PhysicalSize::new(w, h))));
            }
            queue.push_back(Sample("resize", batch * 50));
        }
        queue.push_back(Close);
    } else {
        if matches!(mode, Mode::Windows) {
            for _ in 0..10 {
                queue.extend([Open, Close]);
            }
        }
        let count = if matches!(mode, Mode::Windows) {
            100
        } else {
            1
        };
        for n in 1..=count {
            queue.extend([Open, Sample("open", n), Close, Sample("closed", n)]);
        }
    }
    queue
}

struct Trial<'a> {
    app: App<'a>,
    steps: VecDeque<Step>,
    closing: Option<WindowId>,
    deadline: Option<Instant>,
    replies: Receiver<()>,
}

pub(super) fn run(
    event_loop: EventLoop<typing::Reply>,
    app: App<'_>,
    mode: Mode,
) -> Result<(), &'static str> {
    // One byte per sample. Keep pumping native events even if the observer stalls.
    let (sender, replies) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .spawn(move || {
            let mut byte = [0];
            let mut input = io::stdin().lock();
            while input.read_exact(&mut byte).is_ok() && byte[0] == b'+' {
                if sender.send(()).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| "observer channel setup failed")?;
    let mut trial = Trial {
        app,
        steps: plan(mode),
        closing: None,
        deadline: None,
        replies,
    };
    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop
        .run_app(&mut trial)
        .map_err(|_| "measurement event loop failed")?;
    if let Some(error) = trial.app.failure {
        return Err(error);
    }
    if !trial.steps.is_empty() || trial.deadline.is_some() || trial.app.client.is_some() {
        return Err("measurement interrupted");
    }
    Ok(())
}

impl ApplicationHandler<typing::Reply> for Trial<'_> {
    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.closing == Some(id) && matches!(event, WindowEvent::Destroyed) {
            self.closing = None;
            self.deadline = None;
            el.set_control_flow(ControlFlow::Poll);
        } else {
            self.app.window_event(el, id, event);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if !el.exiting()
            && let Err(error) = self.advance(el)
        {
            self.app.failure = Some(error);
            self.app.shutdown(el);
        }
    }
}

impl Trial<'_> {
    fn advance(&mut self, el: &ActiveEventLoop) -> Result<(), &'static str> {
        if let Some(deadline) = self.deadline {
            if Instant::now() >= deadline {
                return Err("measurement timed out");
            }
            // Window::drop posts a destroy message. Do not reuse or sample yet.
            if self.closing.is_some() {
                el.set_control_flow(ControlFlow::WaitUntil(deadline));
                return Ok(());
            }
            match self.replies.try_recv() {
                Ok(()) => self.deadline = None,
                Err(TryRecvError::Disconnected) => return Err("observer disconnected"),
                Err(TryRecvError::Empty) => {
                    el.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(5),
                    ));
                    return Ok(());
                }
            }
        }
        el.set_control_flow(ControlFlow::Poll);
        let app = &mut self.app;
        match self.steps.pop_front() {
            Some(Step::Open) => {
                if app.client.is_some() {
                    return Err("overlapping windows");
                }
                app.client = Some(Client::open(el, &mut app.workbench, &mut app.text, false)?);
            }
            Some(Step::Close) => {
                let client = app.client.take().ok_or("missing window")?;
                self.closing = Some(client.window.id());
                self.deadline = Some(Instant::now() + Duration::from_secs(10));
                app.workbench.invalidate_surface();
                drop(client);
            }
            Some(Step::Sample(phase, n)) => {
                let mut output = io::stdout().lock();
                writeln!(output, "{phase} {n}")
                    .and_then(|_| output.flush())
                    .map_err(|_| "observer output failed")?;
                self.deadline = Some(Instant::now() + Duration::from_secs(10));
            }
            Some(step) => {
                let client = app.client.as_mut().ok_or("missing window")?;
                let window = &client.window;
                match step {
                    Step::Minimize => {
                        window.set_minimized(true);
                        if window.is_minimized() != Some(true) {
                            return Err("minimize failed");
                        }
                        return Ok(());
                    }
                    Step::Restore => {
                        window.set_minimized(false);
                        if window.is_minimized() != Some(false) {
                            return Err("restore failed");
                        }
                    }
                    Step::Resize(size) => {
                        let requested = LogicalSize::new(size.width, size.height)
                            .to_physical::<u32>(window.scale_factor());
                        let old = window.inner_size();
                        let _ = window.request_inner_size(requested);
                        if old == requested || window.inner_size() != requested {
                            return Err("client size did not change as requested");
                        }
                    }
                    _ => unreachable!(),
                }
                if !client.paint(&mut app.workbench, &mut app.text)? {
                    return Err("unstable measurement frame");
                }
            }
            None => el.exit(),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_series_never_repeats_or_samples_a_different_area() {
        let mut previous = INITIAL;
        let mut count = 0;
        let mut samples = Vec::new();
        for step in plan(Mode::Resize) {
            match step {
                Step::Resize(size) => {
                    assert_ne!(size, previous);
                    previous = size;
                    count += 1;
                }
                Step::Sample("resize", index) => {
                    assert_eq!(previous, INITIAL);
                    assert_eq!(count, 50 + index);
                    samples.push(index);
                }
                _ => {}
            }
        }
        assert_eq!(samples, (0..=1000).step_by(50).collect::<Vec<_>>());
        assert_eq!(count, 1050);
    }

    #[test]
    fn every_window_has_a_matching_close_and_only_measured_pairs_emit_samples() {
        for (mode, warm, total) in [(Mode::Windows, 10, 100), (Mode::Launch, 0, 1)] {
            let mut live = false;
            let mut opened = 0;
            let mut samples = Vec::new();
            for step in plan(mode) {
                match step {
                    Step::Open => {
                        assert!(!live);
                        live = true;
                        opened += 1;
                    }
                    Step::Close => {
                        assert!(live);
                        live = false;
                    }
                    Step::Sample(phase, n) => {
                        assert_eq!(phase, if live { "open" } else { "closed" });
                        assert_eq!(n + warm, opened);
                        samples.push(n);
                    }
                    _ => unreachable!(),
                }
            }
            assert!(!live);
            assert_eq!(opened, total + warm);
            assert_eq!(
                samples,
                (1..=total).flat_map(|n| [n, n]).collect::<Vec<_>>()
            );
        }
    }
}
