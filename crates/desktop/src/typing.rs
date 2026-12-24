//! Ordered practice input. Only an acknowledged page can replace the frame.
mod board;
mod clipboard;
mod diagram;
mod project;
mod review;
mod simulation;
#[cfg(test)]
mod tests;
mod worker;

use super::{Client, Text, Workbench, controls};
use rustide_editor::workbench::{
    ClipboardCommand, ClipboardTarget, Error, SourcePage, Typing, TypingQueue, TypingRequest,
    TypingStatus,
};
use std::{
    sync::mpsc::{SyncSender, TrySendError},
    time::Instant,
};
use winit::{
    event::{ElementState, Ime, WindowEvent},
    event_loop::EventLoopProxy,
    keyboard::{Key, ModifiersState, NamedKey},
};

pub(super) enum Reply {
    Board(Option<Box<rustide_editor::planning::Plan>>, bool, bool),
    Diagram(Option<Box<rustide_editor::workbench::board::diagram::Scene>>),
    Agent(Box<review::Report>),
    Search(
        Box<SourcePage>,
        Option<rustide_editor::workspace::SearchTicket>,
    ),
    Page(Box<SourcePage>),
    ReviewClose(Box<SourcePage>),
    Closed,
    Clipboard(Result<Option<String>, TypingStatus>),
    Refused,
    Stopped,
}

enum Request {
    Diagram(rustide_editor::workbench::board::diagram::Job),
    Board(rustide_editor::workbench::board::Request),
    Agent(Box<review::Op>),
    Search(
        Box<rustide_editor::workbench::TabRequest>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ),
    Type(Box<TypingRequest>),
    File(Box<rustide_editor::workbench::TabRequest>),
    OpenDisk,
    Finish,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Profile {
    Project,
    Practice,
    Compose,
    Burst,
    Small,
    Lines,
    Large,
}

pub(super) fn profile(option: Option<&str>) -> Option<Profile> {
    Some(match option? {
        "--project" => Profile::Project,
        "--type" => Profile::Practice,
        "--compose" => Profile::Compose,
        "--typing-stress" => Profile::Burst,
        "--latency-small" => Profile::Small,
        "--latency-lines" => Profile::Lines,
        "--latency-large" => Profile::Large,
        _ => return None,
    })
}

fn key(
    logical: &Key,
    text: Option<&str>,
    keys: ModifiersState,
    synthetic: bool,
    repeat: bool,
) -> Result<Option<Typing>, Error> {
    use NamedKey as N;
    if synthetic || keys.super_key() {
        return Ok(None);
    }
    let ctrl = keys.control_key();
    let alt = keys.alt_key();
    if !alt {
        if ctrl
            && !repeat
            && let Key::Character(letter) = logical
        {
            if letter.eq_ignore_ascii_case("z") {
                return Ok(Some(if keys.shift_key() {
                    Typing::Redo
                } else {
                    Typing::Undo
                }));
            }
            if !keys.shift_key() && letter.eq_ignore_ascii_case("y") {
                return Ok(Some(Typing::Redo));
            }
            if !keys.shift_key() {
                for (shortcut, command) in [
                    ("c", ClipboardCommand::Copy),
                    ("x", ClipboardCommand::Cut),
                    ("v", ClipboardCommand::Paste),
                ] {
                    if letter.eq_ignore_ascii_case(shortcut) {
                        return Ok(Some(Typing::Clipboard(command)));
                    }
                }
            }
        }
        if let Some(cmd) = controls::movement(logical, ctrl) {
            return Ok(Some(Typing::Move(cmd, keys.shift_key())));
        }
        match logical {
            Key::Named(N::Backspace | N::Delete) => {
                return Ok(Some(Typing::Delete {
                    forward: *logical == Key::Named(N::Delete),
                    word: ctrl,
                }));
            }
            Key::Named(N::Enter) if !ctrl && !repeat => return Ok(Some(Typing::Newline)),
            Key::Named(N::Tab) if !ctrl => {
                return Ok(Some(if keys.shift_key() {
                    Typing::Outdent
                } else {
                    Typing::Tab
                }));
            }
            _ => {}
        }
    }
    // Windows AltGr may be reported as Ctrl+Alt. KeyEvent.text is the
    // authoritative committed value, including dead-key combinations.
    if ctrl != alt || matches!(logical,Key::Named(n) if *n!=N::Space) {
        return Ok(None);
    }
    let Some(s) = text.filter(|s| !s.is_empty() && !s.chars().any(char::is_control)) else {
        return Ok(None);
    };
    if s.len() > Typing::MAX_INSERT_BYTES {
        return Err(Error::SourceLimit);
    }
    Ok(Some(Typing::Insert(s.to_owned())))
}

pub(super) struct Host {
    stream: Option<simulation::Stream>,
    started: Instant,
    tx: SyncSender<Request>,
    files: project::Commands,
    proxy: Option<EventLoopProxy<Reply>>,
    clipboard: Option<ClipboardTarget>,
    draining_clipboard: bool,
    queue: TypingQueue,
    busy: bool,
    blocked: Option<TypingStatus>,
    // Show admission errors after previously accepted keys have drained.
    deferred: Option<TypingStatus>,
    profile: Profile,
    sample: Option<Instant>,
    count: usize,
    closing: bool,
}

impl Host {
    pub fn start(
        profile: Profile,
        folder: Option<std::path::PathBuf>,
        proxy: EventLoopProxy<Reply>,
    ) -> Result<(Self, worker::Job), &'static str> {
        let stream = (profile == Profile::Compose)
            .then(simulation::Stream::new)
            .transpose()?;
        let (tx, job) = worker::start(profile, folder, proxy.clone())?;
        let mut host = Self::new(profile, tx, stream);
        host.proxy = Some(proxy);
        Ok((host, job))
    }

    fn new(profile: Profile, tx: SyncSender<Request>, stream: Option<simulation::Stream>) -> Self {
        Self {
            stream,
            started: Instant::now(),
            tx,
            files: project::Commands::default(),
            proxy: None,
            clipboard: None,
            draining_clipboard: false,
            queue: TypingQueue::default(),
            busy: true,
            blocked: None,
            deferred: None,
            profile,
            sample: None,
            count: 0,
            closing: false,
        }
    }

    pub fn measuring(&self) -> bool {
        !matches!(
            self.profile,
            Profile::Practice | Profile::Compose | Profile::Project
        )
    }

    pub fn project(&self) -> bool {
        self.profile == Profile::Project
    }

    pub fn stream(&mut self, el: &winit::event_loop::ActiveEventLoop, client: &Client) {
        use winit::event_loop::ControlFlow;
        if self.project() {
            el.set_control_flow(
                self.files
                    .review
                    .deadline()
                    .map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
            );
            return;
        }
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        if let Some(title) = stream.tick(Instant::now()) {
            client.window.set_title(&title);
        }
        if let Some(next) = stream.next() {
            el.set_control_flow(ControlFlow::WaitUntil(next));
        } else {
            self.stream = None;
            el.set_control_flow(ControlFlow::Wait);
        }
    }

    pub fn waiting(&self) -> bool {
        self.busy || self.queue.front().is_some()
    }

    pub fn cancel_clipboard(&mut self, ui: &mut Workbench<'_>) {
        // Allow ordinary typing while Windows finishes delayed rendering.
        // No second transfer until the first has actually closed.
        if self.clipboard.take().is_some() {
            self.draining_clipboard = true;
            self.busy = false;
            ui.typing_status(TypingStatus::ClipboardCancelled);
        }
        self.queue.cancel_clipboard();
    }

    pub fn begin_close(&mut self, ui: &mut Workbench<'_>) -> bool {
        if self.project() && !ui.board_allows_close() {
            return true;
        }
        if let Some(job) = ui.diagram_request() {
            self.files.queue_diagram(job);
        }
        self.cancel_clipboard(ui);
        if self.project() {
            self.files.review.dismiss(ui);
            ui.cancel_composition();
            self.files.cancel_scan();
            self.files.pending = None;
            if self.blocked.is_none() && self.deferred.is_none() {
                self.closing = true;
                self.files.quit = true;
            }
            return true;
        }
        self.closing = true;
        self.waiting() || self.draining_clipboard
    }

    fn ime(&mut self, event: &Ime, ui: &mut Workbench<'_>, text: &mut Text) {
        if self.measuring()
            || self.closing
            || self.files.locked()
            || self.blocked.is_some()
            || self.deferred.is_some()
            || !ui.accepts_composition()
        {
            ui.cancel_composition();
            return;
        }
        let result = match event {
            Ime::Enabled => {
                self.queue.end_run();
                // Do not attach an IME selection to a yet unseen worker reply.
                if self.waiting() {
                    self.deferred = Some(TypingStatus::Refused);
                    return;
                }
                ui.begin_composition()
            }
            // On Windows, ending composition can produce an empty result
            // after Backspace or Escape. It cancels the mark without an edit.
            Ime::Commit(value) if value.is_empty() => {
                ui.cancel_composition();
                return;
            }
            Ime::Disabled => {
                ui.cancel_composition();
                return;
            }
            _ if ui.composition().is_none() => return,
            Ime::Preedit(value, cursor) => ui.update_composition(value, *cursor),
            Ime::Commit(value) => ui.commit_composition(value, text).and_then(|request| {
                self.tx
                    .try_send(Request::Type(Box::new(request)))
                    .map_err(|_| Error::Stale)?;
                self.busy = true;
                ui.typing_status(TypingStatus::Pending);
                Ok(())
            }),
        };
        if let Err(error) = result {
            ui.cancel_composition();
            self.blocked = Some(if error == Error::SourceLimit {
                TypingStatus::Limit
            } else {
                TypingStatus::Refused
            });
        }
    }

    // Consume editor shortcuts here so they can never reach an approval,
    // sample tab switch, or another text field on a later frame.
    pub fn intercept(
        &mut self,
        event: &WindowEvent,
        controls: &mut controls::Controls,
        ui: &mut Workbench<'_>,
        text: &mut Text,
    ) -> bool {
        if self.project() && ui.board_open() {
            return self.board_input(event, controls, ui);
        }
        if self.project() && self.review_input(event, controls, ui) {
            return true;
        }
        if self.project() && self.file_input(event, controls, ui) {
            return true;
        }
        match event {
            WindowEvent::Ime(event) => {
                controls.cancel_gesture();
                self.ime(event, ui, text);
                true
            }
            WindowEvent::Focused(false) => {
                ui.cancel_composition();
                self.cancel_clipboard(ui);
                false
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if self.measuring()
                    || self.closing
                    || ui.composition().is_some()
                    || event.state != ElementState::Pressed
                    || *is_synthetic
                    || !ui.is_typing_view()
                    || (ui.frame().focus().is_none()
                        && !self.files.saving
                        && !controls.reveal_key(ui, &event.logical_key))
                {
                    return true;
                }
                controls.cancel_gesture();
                if self.clipboard.is_some() && event.logical_key == Key::Named(NamedKey::Escape) {
                    self.cancel_clipboard(ui);
                    return true;
                }
                if self.deferred.is_some() && self.blocked.is_none() {
                    return true;
                }
                if self.blocked.is_some() {
                    if event.logical_key == Key::Named(NamedKey::Escape)
                        && !event.repeat
                        && !self.busy
                    {
                        self.queue = TypingQueue::default();
                        self.queue.end_run();
                        self.blocked = None;
                        self.deferred = None;
                        ui.typing_status(TypingStatus::Ready);
                    }
                    return true;
                }
                match key(
                    &event.logical_key,
                    event.text.as_deref(),
                    controls.keys,
                    false,
                    event.repeat,
                ) {
                    Ok(Some(input)) => {
                        if self.queue.push(input, self.started.elapsed()).is_err() {
                            self.deferred = Some(TypingStatus::Full);
                        }
                    }
                    Err(_) => self.deferred = Some(TypingStatus::Limit),
                    _ => {}
                }
                true
            }
            WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } => {
                self.waiting()
                    || self.measuring()
                    || self.blocked.is_some()
                    || ui.composition().is_some()
            }
            _ => false,
        }
    }

    fn complete_clipboard(
        &mut self,
        result: Result<Option<String>, TypingStatus>,
        ui: &mut Workbench<'_>,
        text: &mut Text,
    ) -> Result<TypingStatus, TypingStatus> {
        let target = self
            .clipboard
            .take()
            .ok_or(TypingStatus::ClipboardCancelled)?;
        let input = result?;
        let request = ui
            .finish_clipboard(target, input.as_deref(), text)
            .map_err(clipboard_error)?;
        if let Some(request) = request {
            self.tx
                .try_send(Request::Type(Box::new(request)))
                .map_err(|_| TypingStatus::ClipboardFailed)?;
            self.busy = true;
            Ok(TypingStatus::Pending)
        } else {
            Ok(TypingStatus::Copied)
        }
    }

    pub fn receive(
        &mut self,
        reply: Reply,
        ui: &mut Workbench<'_>,
        text: &mut Text,
    ) -> Result<(), &'static str> {
        if self.draining_clipboard && matches!(reply, Reply::Clipboard(_)) {
            self.draining_clipboard = false;
            return Ok(());
        }
        if !self.busy {
            return Err("unexpected practice reply");
        }
        self.busy = false;
        let reply = self.files.complete_search(reply);
        let continue_quit = self.files.quit && self.files.retiring;
        self.files.received();
        match reply {
            Reply::Board(plan, failed, sample) => ui.board_reply(plan, failed, sample),
            Reply::Diagram(scene) => ui.diagram_reply(scene),
            Reply::Agent(report) => self.files.review.receive(*report, ui, self.closing),
            Reply::Search(..) => return Err("unresolved search"),
            Reply::Closed => self.files.closed = true,
            Reply::Clipboard(result) => {
                let status = self
                    .complete_clipboard(result, ui, text)
                    .unwrap_or_else(|s| s);
                ui.typing_status(status);
            }
            Reply::Page(page) => {
                ui.set_source(*page);
                if continue_quit {
                    self.files.quit = ui.source_notice().is_none();
                    self.closing = self.files.quit;
                }
            }
            Reply::ReviewClose(page) => {
                ui.set_source(*page);
                self.closing = true;
            }
            Reply::Refused => self.blocked = Some(TypingStatus::Refused),
            Reply::Stopped => return Err("practice worker stopped"),
        }
        Ok(())
    }

    // Called after submission. An accepted operation remains in the queue
    // until it enters the coordinator. No blocking receive on this thread.
    pub fn drive(
        &mut self,
        ui: &mut Workbench<'_>,
        text: &mut Text,
        client: &mut Client,
    ) -> Result<bool, &'static str> {
        if self.files.closed {
            return Ok(!self.draining_clipboard);
        }
        if self.busy || (self.closing && self.draining_clipboard) {
            return Ok(false);
        }
        if self.files.ready() {
            self.drive_files(ui)?;
            return Ok(false);
        }
        if self.blocked.is_none() && self.queue.front().is_none() {
            self.blocked = self.deferred.take();
        }
        if let Some(status) = self.blocked {
            self.files.pending = None;
            if self.project() {
                self.closing = false;
                self.files.quit = false;
            }
            if self.measuring() {
                return Err("latency input refused");
            }
            ui.typing_status(status);
            client.paint(ui, text)?;
            return Ok(self.closing);
        }
        if self.profile == Profile::Burst {
            if self.queue.front().is_none() {
                match self.count {
                    0 => burst(&mut self.queue)?,
                    1 => {
                        verify_burst(ui)?;
                        history_burst(&mut self.queue, false)?;
                    }
                    2 => {
                        if ui.source_row(0).is_none_or(|row| row.text != Some(""))
                            || ui.source_row(1).is_some()
                            || ui
                                .source_position()
                                .is_none_or(|p| p.anchor != 0 || p.cursor != 0)
                        {
                            return Err("undo lost the original page");
                        }
                        history_burst(&mut self.queue, true)?;
                    }
                    _ => {
                        verify_burst(ui)?;
                        println!("burst passed including undo and redo");
                        return Ok(true);
                    }
                }
                self.count += 1;
            }
        } else if self.measuring() {
            if let Some(instant) = self.sample.take() {
                let us = instant.elapsed().as_micros();
                self.count += 1;
                if ui.source_position().is_none_or(|p| p.cursor != self.count) {
                    return Err("unexpected caret after typing");
                }
                println!("frame {} {us}", self.count);
            }
            if self.count == 21 {
                return Ok(true);
            }
            self.sample = Some(Instant::now());
            let input = key(
                &Key::Character("x".into()),
                Some("x"),
                ModifiersState::empty(),
                false,
                self.count > 0,
            )
            .map_err(|_| "key rejected")?
            .ok_or("missing input")?;
            self.queue
                .push(input, self.started.elapsed())
                .map_err(|_| "benchmark overflow")?;
        }
        let Some((input, time)) = self.queue.front() else {
            if self.project() {
                if self.drive_files(ui)? {
                    client.paint(ui, text)?;
                    client.window.request_redraw();
                }
                return Ok(false);
            }
            return Ok(self.closing);
        };
        if *input == Typing::Save && self.project() {
            if self.drive_save(ui)? {
                client.paint(ui, text)?;
                client.window.request_redraw();
            }
            return Ok(false);
        }
        if let Typing::Clipboard(command) = *input {
            let status = match ui.begin_clipboard(command, text) {
                Ok(_) if self.draining_clipboard => TypingStatus::ClipboardFailed,
                Ok(_) if !client.window.has_focus() => TypingStatus::ClipboardCancelled,
                Ok((target, output)) => {
                    let proxy = self.proxy.clone().ok_or("missing clipboard event sender")?;
                    match clipboard::start(client.window.clone(), proxy, output) {
                        Ok(()) => {
                            self.clipboard = Some(target);
                            self.busy = true;
                            TypingStatus::ClipboardPending
                        }
                        Err(status) => status,
                    }
                }
                Err(Error::Unpresented) => {
                    client.window.request_redraw();
                    return Ok(false);
                }
                Err(Error::InvalidSelection) => TypingStatus::NoSelection,
                Err(error) => clipboard_error(error),
            };
            self.queue.pop();
            ui.typing_status(status);
            client.paint(ui, text)?;
            if !self.busy {
                client.window.request_redraw();
            }
            return Ok(false);
        }
        let result = if let Typing::Move(cmd, extend) = input {
            ui.navigate_source(*cmd, *extend, text)
        } else {
            ui.typing_request(input, time, text).and_then(|req| {
                match self.tx.try_send(Request::Type(Box::new(req))) {
                    Ok(()) => {
                        self.busy = true;
                        Ok(())
                    }
                    Err(TrySendError::Full(_)) => Err(Error::Unpresented),
                    Err(TrySendError::Disconnected(_)) => Err(Error::Stale),
                }
            })
        };
        match result {
            Ok(()) => {
                self.queue.pop();
                if let Some(status) = self.deferred {
                    ui.typing_status(status);
                    client.window.request_redraw();
                } else if self.busy {
                    ui.typing_status(TypingStatus::Pending);
                } else if self.waiting() || self.closing || self.files.pending.is_some() {
                    client.window.request_redraw();
                }
            }
            Err(Error::Unpresented) => {
                client.window.request_redraw();
                return Ok(false);
            }
            Err(Error::Inactive) => return Ok(self.closing && !self.project()),
            Err(e) => {
                if self.measuring() {
                    return Err("invalid benchmark command");
                }
                let status = if e == Error::SourceLimit {
                    TypingStatus::Limit
                } else {
                    TypingStatus::Refused
                };
                self.blocked = Some(status);
                ui.typing_status(status);
            }
        }
        client.paint(ui, text)?;
        Ok(false)
    }
}

fn clipboard_error(error: Error) -> TypingStatus {
    match error {
        Error::SourceLimit => TypingStatus::ClipboardLimit,
        Error::Stale | Error::Inactive | Error::Hidden | Error::Unpresented => {
            TypingStatus::ClipboardCancelled
        }
        _ => TypingStatus::ClipboardFailed,
    }
}

// Replay raw key fields through the same queue, worker, user events and
// surface as interactive typing. Verify every row of the submitted page.
fn burst(queue: &mut TypingQueue) -> Result<(), &'static str> {
    let mut send = |logical: Key, text, keys, repeat| {
        let input = key(&logical, text, keys, false, repeat)
            .map_err(|_| "key rejected")?
            .ok_or("missing key")?;
        queue
            .push(input, std::time::Duration::ZERO)
            .map_err(|_| "burst overflow")
    };
    let plain = ModifiersState::empty();
    for _ in 0..100 {
        for i in 0..48 {
            send(Key::Character("x".into()), Some("x"), plain, i > 0)?;
        }
        for (logical, value) in [("q", "@"), ("7", "{"), ("l", "ł")] {
            send(
                Key::Character(logical.into()),
                Some(value),
                ModifiersState::CONTROL | ModifiersState::ALT,
                false,
            )?;
        }
        send(Key::Named(NamedKey::Enter), Some("\r"), plain, false)?;
    }
    send(Key::Named(NamedKey::ArrowUp), None, plain, false)?;
    send(Key::Character("y".into()), Some("y"), plain, false)
}

fn history_burst(queue: &mut TypingQueue, redo: bool) -> Result<(), &'static str> {
    // 100 typed lines, their newlines and the final insertion after moving.
    for i in 0..201 {
        let mut keys = ModifiersState::CONTROL;
        let letter = if !redo {
            "z"
        } else if i % 2 == 0 {
            "y"
        } else {
            keys |= ModifiersState::SHIFT;
            "Z"
        };
        let input = key(&Key::Character(letter.into()), None, keys, false, false)
            .map_err(|_| "history shortcut rejected")?
            .ok_or("missing history command")?;
        queue
            .push(input, std::time::Duration::ZERO)
            .map_err(|_| "history overflow")?;
    }
    Ok(())
}

fn verify_burst(ui: &Workbench<'_>) -> Result<(), &'static str> {
    let regular = format!("{}@{{ł", "x".repeat(48));
    let last = format!("y{regular}");
    let mut start = 0;
    for n in 0..=100 {
        let row = ui.source_row(n).ok_or("missing row")?;
        let expected = match n {
            99 => last.as_str(),
            100 => "",
            _ => regular.as_str(),
        };
        if row.start != start
            || row.text != Some(expected)
            || row.next != start + expected.len() + usize::from(n < 100)
        {
            return Err("wrong typed content");
        }
        if n == 99
            && ui
                .source_position()
                .is_none_or(|p| p.cursor != start + 1 || p.cursor != p.anchor)
        {
            return Err("wrong final caret");
        }
        start = row.next;
    }
    if ui.source_row(101).is_some() {
        return Err("unexpected trailing content");
    }
    Ok(())
}
