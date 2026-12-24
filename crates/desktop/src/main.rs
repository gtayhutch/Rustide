#![forbid(unsafe_code)]
#![windows_subsystem = "windows"]

mod accessibility;
mod controls;
mod measure;
mod preview;
mod text;
mod typing;

use std::{num::NonZeroU32, sync::Arc};

use rustide_editor::workbench::{Viewport, Workbench};
use softbuffer::{Context, Surface};
use text::Text;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, OwnedDisplayHandle},
    platform::windows::WindowAttributesExtWindows,
    window::{CursorIcon, Window, WindowId},
};

const INITIAL: PhysicalSize<u32> = PhysicalSize::new(1040, 610);

fn main() -> Result<(), &'static str> {
    // One immutable synthetic analysis outlives the entire event loop.
    let facts = preview::analysis()?;
    let mut app = App {
        workbench: preview::workbench(&facts, INITIAL)?,
        controls: controls::Controls::default(),
        typing: None,
        text: Text::load()?,
        client: None,
        failure: None,
    };
    let mut args = std::env::args_os().skip(1);
    let mut arg = args.next();
    if arg.as_deref() == Some(std::ffi::OsStr::new("--high-contrast")) {
        app.workbench.set_high_contrast(true);
        arg = args.next();
    }
    let option = arg.as_deref().and_then(|v| v.to_str());
    if option == Some("--accessibility") {
        return accessibility::check(&mut app.workbench, &mut app.text);
    }
    if option == Some("--caret") {
        app.workbench
            .set_source(preview::source(0).map_err(|_| "could not open sample")?);
    }
    let event_loop = EventLoop::<typing::Reply>::with_user_event()
        .build()
        .map_err(|_| "could not initialize the event loop")?;
    if let Some(mode) = option.and_then(measure::mode) {
        return measure::run(event_loop, app, mode);
    }
    let mut job = None;
    if let Some(profile) = typing::profile(option) {
        let folder = if profile == typing::Profile::Project {
            let path = args
                .next()
                .filter(|_| args.next().is_none())
                .ok_or("expected one disposable project folder")?;
            Some(std::path::PathBuf::from(path))
        } else {
            None
        };
        let (host, thread) = typing::Host::start(profile, folder, event_loop.create_proxy())?;
        app.typing = Some(host);
        job = Some(thread);
    }
    let result = event_loop
        .run_app(&mut app)
        .map_err(|_| "window event loop failed");
    // Only after the native loop returns may shutdown wait for disk I/O.
    drop(app.typing.take());
    if let Some(thread) = job {
        thread.join().map_err(|_| "practice worker interrupted")??;
    }
    result?;
    app.failure.map_or(Ok(()), Err)
}

struct App<'a> {
    workbench: Workbench<'a>,
    controls: controls::Controls,
    typing: Option<typing::Host>,
    text: Text,
    client: Option<Client>,
    failure: Option<&'static str>,
}

impl App<'_> {
    fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        self.client = None;
        event_loop.exit();
    }
}

impl ApplicationHandler<typing::Reply> for App<'_> {
    fn user_event(&mut self, el: &ActiveEventLoop, reply: typing::Reply) {
        let Some(host) = &mut self.typing else { return };
        if matches!(reply, typing::Reply::Clipboard(_))
            && self.client.as_ref().is_none_or(|c| !c.window.has_focus())
        {
            host.cancel_clipboard(&mut self.workbench);
        }
        self.controls.cancel_gesture();
        // Only the isolated timing driver injects input without OS focus.
        if host.measuring() {
            self.workbench.set_active(true);
        }
        let result = host
            .receive(reply, &mut self.workbench, &mut self.text)
            .and_then(|_| {
                if let Some(client) = &mut self.client {
                    let submitted = client.paint(&mut self.workbench, &mut self.text)?;
                    if host.measuring() && !submitted {
                        return Err("unstable timing frame");
                    }
                }
                Ok(())
            });
        if let Err(e) = result {
            self.failure = Some(e);
            self.shutdown(el);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let (Some(host), Some(client)) = (&mut self.typing, &mut self.client) {
            host.stream(el, client);
            match host.drive(&mut self.workbench, &mut self.text, client) {
                Ok(true) => self.shutdown(el),
                Ok(false) => {}
                Err(e) => {
                    self.failure = Some(e);
                    self.shutdown(el);
                }
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.client.is_some() || event_loop.exiting() {
            return;
        }
        let measuring = self.typing.as_ref().is_some_and(typing::Host::measuring);
        match Client::open(event_loop, &mut self.workbench, &mut self.text, !measuring) {
            Ok(client) => {
                if self.typing.as_ref().is_some_and(typing::Host::project) {
                    client.window.set_title(
                        "Rustide · Synthetic project · Ctrl+Shift+D Diagram · Ctrl+Shift+B Board · Ctrl+Shift+R Review · F8 High contrast · Only completed checkpoints survive shutdown",
                    );
                }
                self.client = Some(client);
            }
            Err(error) => {
                self.failure = Some(error);
                self.shutdown(event_loop);
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(client) = &mut self.client else {
            return;
        };
        if client.window.id() != id {
            return;
        }
        if let WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } = &event
            && event.state == winit::event::ElementState::Pressed
            && !self.typing.as_ref().is_some_and(typing::Host::measuring)
            && self
                .controls
                .view_key(&mut self.workbench, &event.logical_key, event.repeat)
        {
            if let Err(error) = client.paint(&mut self.workbench, &mut self.text) {
                self.failure = Some(error);
                self.shutdown(event_loop);
            }
            return;
        }
        if let Some(host) = &mut self.typing {
            if matches!(event, WindowEvent::CloseRequested)
                && !host.measuring()
                && host.begin_close(&mut self.workbench)
            {
                client.window.request_redraw();
                return;
            }
            if matches!(
                event,
                WindowEvent::Focused(false) | WindowEvent::CloseRequested
            ) {
                client.sync_ime(false, None);
            }
            if matches!(event, WindowEvent::Ime(winit::event::Ime::Enabled)) {
                client.ime_area = None;
            }
            if host.intercept(
                &event,
                &mut self.controls,
                &mut self.workbench,
                &mut self.text,
            ) {
                if self.workbench.awaiting_release() {
                    return;
                }
                if host.project() && !host.waiting() {
                    if let Err(e) = client.paint(&mut self.workbench, &mut self.text) {
                        self.failure = Some(e);
                        self.shutdown(event_loop);
                    }
                } else if (!host.waiting() || matches!(event, WindowEvent::Ime(_)))
                    && !host.measuring()
                {
                    client.window.request_redraw();
                }
                return;
            }
            if host.measuring() && matches!(event, WindowEvent::Focused(_)) {
                return;
            }
        }
        if self.workbench.source_caret().is_some()
            || self.typing.as_ref().is_some_and(typing::Host::project)
            || matches!(
                event,
                WindowEvent::ModifiersChanged(_) | WindowEvent::Focused(_)
            )
        {
            let changed = self
                .controls
                .input(&event, &mut self.workbench, &mut self.text);
            if changed {
                // Complete the submission before dispatching another repeat or drag.
                if let Err(error) = client.paint(&mut self.workbench, &mut self.text) {
                    self.failure = Some(error);
                    self.shutdown(event_loop);
                }
                return;
            }
        }
        let result = match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                return self.shutdown(event_loop);
            }
            WindowEvent::Resized(size) => {
                client.window.request_redraw();
                fit(&mut self.workbench, size, client.window.scale_factor()).map(|_| ())
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.workbench.invalidate_surface();
                client.window.request_redraw();
                Ok(())
            }
            WindowEvent::CursorMoved { position, .. } => {
                let over_text = self
                    .text
                    .source_point(&self.workbench, position.x, position.y)
                    .is_some()
                    || self
                        .text
                        .hit(self.workbench.frame(), position.x, position.y)
                        .is_some();
                client.window.set_cursor(if over_text {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                });
                Ok(())
            }
            WindowEvent::Focused(active) => {
                self.workbench.set_active(active);
                client.window.request_redraw();
                Ok(())
            }
            WindowEvent::RedrawRequested => client
                .paint(&mut self.workbench, &mut self.text)
                .map(|_| ()),
            _ => return,
        };
        if let Err(error) = result {
            self.failure = Some(error);
            self.shutdown(event_loop);
        }
    }
}

// Keep the window alive through surface teardown, all on the event-loop thread.
struct Client {
    surface: Surface<OwnedDisplayHandle, Arc<Window>>,
    window: Arc<Window>,
    ime_allowed: bool,
    ime_area: Option<rustide_editor::workbench::Rect>,
}

impl Client {
    fn sync_ime(&mut self, allowed: bool, area: Option<rustide_editor::workbench::Rect>) {
        if self.ime_allowed != allowed {
            self.window.set_ime_allowed(allowed);
            self.ime_allowed = allowed;
            self.ime_area = None;
        }
        if allowed
            && area != self.ime_area
            && let Some(r) = area
        {
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(r.x as i32, r.y as i32),
                PhysicalSize::new(r.width, r.height),
            );
            self.ime_area = Some(r);
        }
    }

    fn open(
        event_loop: &ActiveEventLoop,
        ui: &mut Workbench<'_>,
        text: &mut Text,
        activate: bool,
    ) -> Result<Self, &'static str> {
        let attributes = Window::default_attributes()
            .with_title("Rustide · F8 High contrast")
            .with_active(activate)
            .with_visible(false)
            .with_drag_and_drop(false)
            .with_inner_size(LogicalSize::new(INITIAL.width, INITIAL.height))
            .with_min_inner_size(LogicalSize::new(480, 320))
            .with_max_inner_size(PhysicalSize::new(
                5120,
                (Viewport::MAX_BYTES / 4 / 5120) as u32,
            ));
        // Window creation must be the first COM user on this fresh main thread.
        // winit 0.30.13's taskbar code assumes COM initialization succeeded.
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|_| "window creation failed")?,
        );
        let context = Context::new(event_loop.owned_display_handle())
            .map_err(|_| "display context creation failed")?;
        let surface =
            Surface::new(&context, Arc::clone(&window)).map_err(|_| "surface creation failed")?;
        let mut client = Self {
            surface,
            window,
            ime_allowed: false,
            ime_area: None,
        };
        ui.set_active(client.window.has_focus());
        if !client.paint(ui, text)? {
            return Err("initial window had no stable drawable area");
        }
        client.window.set_visible(true);
        client.window.request_redraw();
        Ok(client)
    }

    fn paint(&mut self, ui: &mut Workbench<'_>, text: &mut Text) -> Result<bool, &'static str> {
        // Resize events can lag the actual client area, including on restore.
        let Some(size) = fit(ui, self.window.inner_size(), self.window.scale_factor())? else {
            ui.cancel_composition();
            self.sync_ime(false, None);
            return Ok(false);
        };
        self.surface
            .resize(size.width, size.height)
            .map_err(|_| "surface resize failed")?;
        let pixels = self
            .surface
            .buffer_mut()
            .map_err(|_| "surface buffer unavailable")?;
        let stable = preview::paint(ui, text, pixels, |buffer| {
            self.window.pre_present_notify();
            buffer.present().map_err(|_| "frame submission failed")?;
            Ok((self.window.inner_size(), self.window.scale_factor()))
        })?;
        if !stable {
            self.window.request_redraw();
        } else {
            let allowed =
                ui.accepts_composition() && self.window.has_focus() && text.candidate.is_some();
            if !allowed {
                ui.cancel_composition();
            }
            self.sync_ime(allowed, text.candidate);
        }
        Ok(stable)
    }
}

fn fit(
    ui: &mut Workbench<'_>,
    size: PhysicalSize<u32>,
    scale: f64,
) -> Result<Option<PhysicalSize<NonZeroU32>>, &'static str> {
    let extent = frame_size(size, scale)?;
    if extent.is_none() {
        ui.invalidate_surface();
    } else if ui.frame().viewport().physical_size() != (size.width, size.height)
        || ui.frame().viewport().scale() != scale
    {
        ui.resize_scaled(size.width, size.height, scale)
            .map_err(|_| "workbench resize failed")?;
    }
    Ok(extent)
}

fn frame_size(
    size: PhysicalSize<u32>,
    scale: f64,
) -> Result<Option<PhysicalSize<NonZeroU32>>, &'static str> {
    let (Some(width), Some(height)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
    else {
        return Ok(None);
    };
    // Apply the editor frame budget even if the OS bypasses the resize limits.
    Viewport::for_client(size.width, size.height, scale)
        .map(|view| view.map(|_| PhysicalSize::new(width, height)))
        .map_err(|_| "unsupported display scale or frame size")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustide_editor::workbench::{Error, Input, Key, Pane, Target};

    const ENTER: Input = Input::Key(Key::Enter);

    fn render(text: &mut Text, ui: &mut Workbench<'_>, size: PhysicalSize<u32>) -> Vec<u32> {
        let mut pixels = vec![u32::MAX; (size.width * size.height) as usize];
        assert!(preview::paint(ui, text, pixels.as_mut_slice(), |_| Ok((size, 1.0))).unwrap());
        pixels
    }

    #[test]
    fn native_pixels_match_the_workbench_on_resize_and_clean_exposure() {
        let mut text = Text::load().unwrap();
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        for size in [
            INITIAL,
            PhysicalSize::new(480, 320),
            PhysicalSize::new(900, 690),
        ] {
            assert!(fit(&mut ui, size, 1.0).unwrap().is_some());
            assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
            let pixels = render(&mut text, &mut ui, size);
            let frame = ui.frame();
            let tabs: Vec<_> = frame
                .items()
                .iter()
                .filter_map(|item| match item.target {
                    Target::Tab(i) => Some((i, item.selected)),
                    _ => None,
                })
                .collect();
            assert_eq!(tabs, [(0, false), (1, true), (2, false), (3, false)]);
            let left = frame.pane(Pane::Services);
            let right = frame.pane(Pane::Dependencies);
            assert_eq!((left.total(), right.total()), (7, 4));
            assert_eq!(left.bounds().width + 1, right.bounds().x);
            assert_eq!(right.bounds().x + right.bounds().width, size.width);
            assert_eq!(right.bounds().height + 92, size.height);
            let mut expected = vec![0; pixels.len()];
            frame.paint(&mut expected).unwrap();
            text.draw(frame, &mut expected);
            assert!(
                pixels
                    .iter()
                    .zip(expected)
                    .all(|(&p, argb)| p == argb & 0x00ff_ffff)
            );
            assert!(pixels.contains(&0x70c5a5)); // active tab
            assert!(pixels.contains(&0xb04421)); // unsaved marker
            let old = ui.capture(ENTER).unwrap();
            assert!(render(&mut text, &mut ui, size) == pixels);
            assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
        }
    }

    #[test]
    fn a_changed_client_or_failed_submission_cannot_confirm_the_frame() {
        let mut text = Text::load().unwrap();
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        let mut pixels = vec![0; (INITIAL.width * INITIAL.height) as usize];
        let changed = PhysicalSize::new(INITIAL.height, INITIAL.width);
        assert_eq!(
            preview::paint(&mut ui, &mut text, pixels.as_mut_slice(), |_| Ok((
                changed, 1.0
            ))),
            Ok(false)
        );
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        fit(&mut ui, changed, 1.0).unwrap();
        render(&mut text, &mut ui, changed);
        assert!(ui.capture(ENTER).is_ok());
        assert_eq!(
            preview::paint(&mut ui, &mut text, pixels, |_| Err("copy failed")),
            Err("copy failed")
        );
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        assert!(
            preview::paint(&mut ui, &mut text, vec![0; 8], |_| panic!(
                "short buffer submitted"
            ))
            .is_err()
        );
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
    }

    #[test]
    fn restore_and_focus_changes_require_new_paint() {
        let mut text = Text::load().unwrap();
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        let original = render(&mut text, &mut ui, INITIAL);
        assert!(
            fit(&mut ui, PhysicalSize::new(0, 0), 1.0)
                .unwrap()
                .is_none()
        );
        fit(&mut ui, INITIAL, 1.0).unwrap();
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        assert!(render(&mut text, &mut ui, INITIAL) == original);
        ui.set_active(false);
        render(&mut text, &mut ui, INITIAL);
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Inactive));
        ui.set_active(true);
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        render(&mut text, &mut ui, INITIAL);
        assert!(ui.capture(ENTER).is_ok());
    }

    #[test]
    fn empty_client_defers_drawing_until_restored() {
        for (width, height) in [(0, 0), (0, 320), (480, 0), (479, 320), (480, 319)] {
            assert_eq!(frame_size(PhysicalSize::new(width, height), 1.0), Ok(None));
        }
        let restored = frame_size(PhysicalSize::new(480, 320), 1.0)
            .unwrap()
            .unwrap();
        assert_eq!((restored.width.get(), restored.height.get()), (480, 320));
    }

    #[test]
    fn rejects_oversized_frames_before_allocating() {
        assert!(frame_size(PhysicalSize::new(3840, 2160), 1.0).is_ok());
        assert!(
            frame_size(PhysicalSize::new(5120, 2880), 3.0)
                .unwrap()
                .is_some()
        );
        assert!(frame_size(PhysicalSize::new(5120, 3073), 3.0).is_err());
        assert_eq!(frame_size(PhysicalSize::new(640, 400), 2.0), Ok(None));
        assert!(frame_size(PhysicalSize::new(4096, 4096), 1.0).is_err());
        assert!(frame_size(PhysicalSize::new(u32::MAX, 1), 1.0).is_err());
    }
}
