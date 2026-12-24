//! Disposable project documents. Only the session can approve a
//! close. A disappearing event loop never means discard.
mod storage;
#[cfg(test)]
mod tests;
use super::{
    Host, Reply, Request,
    worker::{self, NAME},
};
use crate::controls::Controls;
use rustide_editor::workspace::controls::Action;
use rustide_editor::{
    workbench::{Error, Input, Key, RecoveryControl, TabAction, Target, TypingStatus, Workbench},
    workspace::{FileError, RecoveryWorker},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{path::Path, sync::mpsc::Receiver};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::EventLoopProxy,
    keyboard::{Key as Logical, ModifiersState, NamedKey},
};

fn start(folder: &Path) -> Result<RecoveryWorker, &'static str> {
    let host =
        storage::Storage::open(folder).map_err(|_| "expected an unused synthetic project")?;
    RecoveryWorker::start_with_host(folder, host).map_err(|_| "private storage verification failed")
}

fn open(worker: &RecoveryWorker, restart: bool) -> Result<Reply, &'static str> {
    let input = worker
        .submit(move |s| {
            if restart && let Some(input) = s.restart_input() {
                return Ok(input);
            }
            match s.open_tab(NAME) {
                Ok(_) => Ok(s.source_input()),
                Err(_) if !restart => Ok(s.recovery_input()),
                Err(e) => Err(e),
            }
        })
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?
        .map_err(|_| "could not open synthetic document")?;
    Ok(Reply::Page(Box::new(
        input.prepare_editor().map_err(|_| "invalid project page")?,
    )))
}

// This is the coordinator, not the window or recovery thread. Only one
// ticket can be active. Never wait for a blocked disk read to acknowledge Esc.
fn search(
    worker: &RecoveryWorker,
    request: rustide_editor::workbench::TabRequest,
    cancel: &AtomicBool,
) -> Result<Reply, &'static str> {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let start = worker
        .submit(move |s| s.start_editor_search(request))
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?;
    let (ticket, result) = match start {
        Ok(ticket) => {
            let result = loop {
                if cancel.load(Ordering::Acquire) || started.elapsed() >= Duration::from_secs(15) {
                    ticket.cancel();
                    break Err(FileError::StaleSearch);
                }
                match ticket.try_take() {
                    Ok(Some(results)) => break Ok(results),
                    Err(e) => break Err(e),
                    Ok(None) => std::thread::sleep(Duration::from_millis(4)),
                }
            };
            (Some(ticket), result)
        }
        Err(e) => (None, Err(e)),
    };
    let page = worker
        .submit(move |s| s.editor_results(result))
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?
        .prepare_editor()
        .map_err(|_| "invalid search page")?;
    Ok(Reply::Search(Box::new(page), ticket))
}

fn resolve(worker: &RecoveryWorker, request: Request) -> Result<Reply, &'static str> {
    match request {
        Request::Diagram(job) => super::diagram::resolve(worker, job),
        Request::Board(job) => super::board::resolve(worker, job),
        Request::Agent(op) => super::review::resolve(worker, *op),
        Request::Search(req, cancel) => search(worker, *req, &cancel),
        Request::Type(req) => Ok(match worker::prepare(worker, &req, false, true) {
            Ok(page) => Reply::Page(Box::new(page)),
            Err(e) => e,
        }),
        Request::Finish => Ok(Reply::Closed),
        Request::OpenDisk => open(worker, false),
        Request::File(req) => {
            let (closed, review, input) = worker
                .submit(move |s| {
                    let close = matches!(req.action(), TabAction::Close(..));
                    let active_close = matches!(req.action(),TabAction::Close(i,_) if s.tabs().nth(i).is_some_and(|tab| Some(tab.id())==s.active_tab()));
                    let (result, input) = s.apply_editor_command(*req, crate::text::selectable);
                    (
                        close && result.is_ok() && s.active_tab().is_none(),
                        active_close && matches!(result, Err(FileError::StaleClose)),
                        input,
                    )
                })
                .map_err(|_| "worker unavailable")?
                .recv()
                .map_err(|_| "worker stopped")?;
            if closed {
                return Ok(Reply::Closed);
            }
            let page = Box::new(
                input
                    .prepare_editor()
                    .map_err(|_| "invalid response page")?,
            );
            // The timer can create the first draft while a prompt is up.
            // Show the new choices with Cancel selected. Never replay approval.
            Ok(if review {
                Reply::ReviewClose(page)
            } else {
                Reply::Page(page)
            })
        }
    }
}

pub(super) fn serve(
    folder: &Path,
    proxy: &EventLoopProxy<Reply>,
    requests: Receiver<Request>,
) -> Result<(), &'static str> {
    let mut worker = start(folder)?;
    proxy
        .send_event(open(&worker, true)?)
        .map_err(|_| "window unavailable")?;
    for request in requests {
        let reply = resolve(&worker, request)?;
        if matches!(reply, Reply::Closed) {
            // Also protects against a mistaken Finish while a tab is open.
            worker.shutdown().map_err(|_| "session still open")?;
            let _ = proxy.send_event(reply);
            return Ok(());
        }
        if proxy.send_event(reply).is_err() {
            break;
        }
    }
    retain_drafts(&worker)?;
    worker.shutdown().map_err(|_| "session still open")
}

// Window loss can race the last edits. A failed checkpoint for one
// document must not prevent us trying the other open documents.
fn retain_drafts(worker: &RecoveryWorker) -> Result<(), &'static str> {
    worker
        .submit(|s| {
            let ids: Vec<_> = s.tabs().map(|t| t.id()).collect();
            let mut status = Ok(());
            for id in ids {
                let result = s.request_close(id).and_then(|request| {
                    s.close(
                        request,
                        rustide_editor::workspace::CloseChoice::KeepRecovery,
                    )
                });
                status = status.and(result.map(|_| ()));
            }
            status
        })
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?
        .map_err(|_| "could not verify recovery")
}

#[derive(Default)]
pub(super) struct Commands {
    pub(super) review: super::review::Controller,
    pub(super) quit: bool,
    pub(super) retiring: bool,
    scan: Option<Arc<AtomicBool>>,
    pub(super) pending: Option<(Key, String)>,
    request: Option<Request>,
    in_flight: bool,
    pub(super) saving: bool,
    pub(super) closed: bool,
}

impl Commands {
    pub(super) fn cancel_scan(&self) {
        if let Some(cancel) = &self.scan {
            cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn complete_search(&mut self, reply: Reply) -> Reply {
        if let Reply::Search(mut page, ticket) = reply {
            if self
                .scan
                .take()
                .is_none_or(|cancel| cancel.load(Ordering::Acquire))
            {
                if let Some(ticket) = ticket {
                    ticket.cancel();
                }
                page.cancel_search();
            }
            Reply::Page(page)
        } else {
            reply
        }
    }

    // File verification can still be running when Ctrl+F arrives. Once a
    // filter is requested, subsequent text must never join the source queue.
    // Enter has no authority until the new field has actually been presented.
    fn filter_input(
        &mut self,
        command: Option<Key>,
        key: &Logical,
        plain: bool,
        text: Option<&str>,
    ) -> bool {
        use rustide_editor::workbench::MAX_FILTER_BYTES;
        if let Some((Key::Find | Key::FindInFiles | Key::ShowPalette, value)) = &mut self.pending {
            if plain {
                match key {
                    Logical::Named(NamedKey::Escape) => self.pending = None,
                    Logical::Named(NamedKey::Backspace) => {
                        if value.len() > MAX_FILTER_BYTES {
                            value.clear();
                        } else {
                            value.pop();
                        }
                    }
                    _ if value.len() <= MAX_FILTER_BYTES => {
                        if let Some(c) = field_char(text) {
                            // Keep one excess scalar so the field shows its
                            // normal error instead of silently truncating.
                            value.push(c);
                        }
                    }
                    _ => {}
                }
            }
            return true;
        }
        if let Some(key @ (Key::Find | Key::FindInFiles | Key::ShowPalette)) = command
            && self.pending.is_none()
            && (!self.locked() || self.saving)
        {
            self.pending = Some((key, String::new()));
            return true;
        }
        false
    }

    pub(super) fn ready(&self) -> bool {
        self.request.is_some()
    }
    pub(super) fn locked(&self) -> bool {
        self.pending.is_some() || self.request.is_some() || self.in_flight || self.closed
    }
    pub(super) fn received(&mut self) {
        self.retiring = false;
        self.in_flight = false;
        self.saving = false;
    }

    pub(super) fn queue_diagram(&mut self, job: rustide_editor::workbench::board::diagram::Job) {
        self.request = Some(Request::Diagram(job));
    }

    fn collect(&mut self, ui: &mut Workbench<'_>) {
        if let Some(job) = ui.diagram_request() {
            self.queue_diagram(job);
            return;
        }
        if let Some(job) = ui.board_request() {
            self.request = Some(Request::Board(job));
            return;
        }
        if let Some(choice) = ui.take_review_choice() {
            self.review.choose(choice, ui);
            return;
        }
        if let Some(request) = ui.take_tab_request() {
            if matches!(request.action(), TabAction::Edit(_, Action::FindInFiles)) {
                let cancel = Arc::new(AtomicBool::new(false));
                self.scan = Some(cancel.clone());
                self.request = Some(Request::Search(Box::new(request), cancel));
                ui.typing_status(TypingStatus::Searching);
                return;
            }
            self.retiring = matches!(request.action(), TabAction::Close(..));
            self.saving = matches!(request.action(), TabAction::Save(_));
            self.request = Some(Request::File(Box::new(request)));
            ui.typing_status(if self.saving {
                TypingStatus::Saving
            } else {
                TypingStatus::Pending
            });
        } else if ui.source_position().is_none()
            && ui.frame().focus() == Some(Target::Recovery(RecoveryControl::Open))
        {
            // Leaving startup recovery chooses the on-disk document. Any
            // detached drafts remain available through the recovery center.
            self.request = Some(Request::OpenDisk);
        }
    }

    pub(super) fn dispatch(&mut self, ui: &mut Workbench<'_>, input: Input) -> Result<(), Error> {
        let deciding = matches!(ui.frame().focus(), Some(Target::Decision(_)));
        let pending = ui.capture(input)?;
        ui.dispatch(pending)?;
        self.collect(ui);
        if deciding && !self.retiring && !matches!(ui.frame().focus(), Some(Target::Decision(_))) {
            self.quit = false;
        }
        Ok(())
    }
}

fn field_char(text: Option<&str>) -> Option<char> {
    let mut chars = text?.chars();
    let c = chars.next()?;
    (!c.is_control() && chars.next().is_none()).then_some(c)
}

fn shortcut(key: &Logical, keys: ModifiersState, repeat: bool) -> Option<Key> {
    if repeat || keys.alt_key() || keys.super_key() {
        return None;
    }
    if !keys.control_key() {
        return match (key, keys.shift_key()) {
            (Logical::Named(NamedKey::F1), false) => Some(Key::ShowPalette),
            (Logical::Named(NamedKey::F3), false) => Some(Key::FindNext),
            (Logical::Named(NamedKey::F3), true) => Some(Key::FindPrevious),
            (Logical::Named(NamedKey::F4), false) => Some(Key::NextResult),
            (Logical::Named(NamedKey::F4), true) => Some(Key::PreviousResult),
            _ => None,
        };
    }
    if *key == Logical::Named(NamedKey::Tab) {
        return Some(if keys.shift_key() {
            Key::PreviousTab
        } else {
            Key::NextTab
        });
    }
    let Logical::Character(c) = key else {
        return None;
    };
    match (c.as_str(), keys.shift_key()) {
        ("b" | "B", true) => Some(Key::Board(rustide_editor::workbench::board::Control::Open)),
        ("d" | "D", true) => Some(Key::Board(
            rustide_editor::workbench::board::Control::Diagram,
        )),
        ("r" | "R", true) => Some(Key::Agent(rustide_editor::workbench::review::Choice::Open)),
        ("p" | "P", true) => Some(Key::ShowPalette),
        ("f" | "F", false) => Some(Key::Find),
        ("f" | "F", true) => Some(Key::FindInFiles),
        ("o" | "O", false) | ("e" | "E", true) => Some(Key::Explorer),
        ("h" | "H", true) => Some(Key::Results),
        ("a" | "A", false) => Some(Key::SelectAll),
        ("s" | "S", false) => Some(Key::Save),
        ("s" | "S", true) => Some(Key::SaveCopy),
        ("d" | "D", false) => Some(Key::Compare),
        ("r" | "R", false) => Some(Key::Recovery),
        ("w" | "W" | "q" | "Q", false) => Some(Key::CloseTab),
        _ => None,
    }
}

pub(super) fn modal(key: &Logical, shift: bool, repeat: bool) -> Option<Key> {
    use NamedKey as N;
    Some(match key {
        Logical::Named(N::Escape) if !repeat => Key::Escape,
        Logical::Named(N::Enter) if !repeat => Key::Enter,
        Logical::Named(N::Tab) if shift => Key::BackTab,
        Logical::Named(N::Tab) => Key::Tab,
        Logical::Named(N::Backspace) => Key::Backspace,
        Logical::Named(N::ArrowUp) => Key::Up,
        Logical::Named(N::ArrowDown) => Key::Down,
        Logical::Named(N::ArrowLeft) => Key::Left,
        Logical::Named(N::ArrowRight) => Key::Right,
        Logical::Named(N::Home) => Key::Home,
        Logical::Named(N::End) => Key::End,
        Logical::Named(N::PageUp) => Key::PageUp,
        Logical::Named(N::PageDown) => Key::PageDown,
        Logical::Named(N::F7) if shift => Key::PreviousChange,
        Logical::Named(N::F7) => Key::NextChange,
        _ => return None,
    })
}

impl Host {
    pub(super) fn file_input(
        &mut self,
        event: &WindowEvent,
        controls: &mut Controls,
        ui: &mut Workbench<'_>,
    ) -> bool {
        match event {
            WindowEvent::Focused(false) => {
                self.files.pending = None;
                self.files.cancel_scan();
                if !self.files.retiring {
                    self.files.quit = false;
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                if !self.files.retiring =>
            {
                self.files.quit = false;
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => {
                if self.closing
                    || ui.composition().is_some()
                    || self.blocked.is_some()
                    || self.deferred.is_some()
                {
                    return false;
                }
                let keys = controls.keys;
                let command = shortcut(&event.logical_key, keys, event.repeat);
                if command == Some(Key::CloseTab) {
                    self.begin_close(ui);
                    if matches!(&event.logical_key,Logical::Character(c) if c.eq_ignore_ascii_case("w"))
                    {
                        self.files.quit = false;
                    }
                    return true;
                }
                if self.files.scan.is_some()
                    && event.logical_key == Logical::Named(NamedKey::Escape)
                {
                    self.files.cancel_scan();
                    return true;
                }
                let plain = !keys.control_key() && !keys.alt_key() && !keys.super_key();
                if ui.is_typing_view()
                    && self.files.filter_input(
                        command,
                        &event.logical_key,
                        plain,
                        event.text.as_deref(),
                    )
                {
                    controls.cancel_gesture();
                    self.queue.end_run();
                    return true;
                }
                if command == Some(Key::Save)
                    && ui.is_typing_view()
                    && (!self.files.locked() || self.files.saving)
                {
                    controls.cancel_gesture();
                    if self
                        .queue
                        .push(super::Typing::Save, self.started.elapsed())
                        .is_err()
                    {
                        self.deferred = Some(TypingStatus::Full);
                    }
                    return true;
                }
                if self.files.locked() {
                    return !self.files.saving;
                }
                if ui.frame().focus().is_none() {
                    return !controls.reveal_key(ui, &event.logical_key);
                }
                if ui.is_typing_view() {
                    if let Some(key) = command {
                        controls.cancel_gesture();
                        self.queue.end_run();
                        self.files.pending = Some((key, String::new()));
                        return true;
                    }
                    if event.logical_key == Logical::Named(NamedKey::Escape) && !self.waiting() {
                        let _ = self.files.dispatch(ui, Input::Key(Key::Escape));
                        return true;
                    }
                    return false;
                }
                if let Some(key) = command.or_else(|| {
                    plain
                        .then(|| modal(&event.logical_key, keys.shift_key(), event.repeat))
                        .flatten()
                }) {
                    let _ = self.files.dispatch(ui, Input::Key(key));
                } else if plain && let Some(c) = field_char(event.text.as_deref()) {
                    let _ = self.files.dispatch(ui, Input::Text(c));
                }
                return true;
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if self.waiting()
                    || self.files.locked()
                    || self.closing
                    || self.blocked.is_some()
                    || ui.composition().is_some()
                {
                    return true;
                }
                let point = controls.point(ui);
                if *state == ElementState::Pressed {
                    let Some((x, y)) = point else { return true };
                    if matches!(ui.frame().hit(x, y), None | Some(Target::SourceLine(_))) {
                        return !ui.is_typing_view();
                    }
                    controls.cancel_gesture();
                    let _ = self.files.dispatch(ui, Input::Press { x, y });
                    return true;
                } else if ui.awaiting_release() {
                    let (x, y) = point.unwrap_or((u32::MAX, u32::MAX));
                    let _ = self.files.dispatch(ui, Input::Release { x, y });
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    pub(super) fn drive_save(&mut self, ui: &mut Workbench<'_>) -> Result<bool, &'static str> {
        match self.files.dispatch(ui, Input::Key(Key::Save)) {
            Ok(()) => {
                self.queue.pop();
                if self.files.ready() {
                    self.drive_files(ui)?;
                }
            }
            Err(Error::Inactive) => return Ok(false),
            Err(Error::Unpresented) => {}
            Err(_) => self.blocked = Some(TypingStatus::Refused),
        }
        Ok(true)
    }

    pub(super) fn drive_files(&mut self, ui: &mut Workbench<'_>) -> Result<bool, &'static str> {
        // begin_close discards review actions but may queue a focus release.
        // Its refreshed source must arrive before we present a close prompt.
        if self.files.request.is_none() {
            self.files.request = self.files.review.poll(ui, std::time::Instant::now());
        }
        if self.files.request.is_none() {
            let result = if let Some((key, text)) = &self.files.pending {
                if matches!(key, Key::Find | Key::FindInFiles | Key::ShowPalette) {
                    ui.open_editor_filter(*key, text)
                } else {
                    self.files.dispatch(ui, Input::Key(*key))
                }
            } else if self.closing {
                if ui.source_position().is_none() {
                    self.files.request = Some(Request::Finish);
                    Ok(())
                } else {
                    ui.request_editor_close().map(|()| self.files.collect(ui))
                }
            } else {
                return Ok(false);
            };
            match result {
                Err(Error::Unpresented) => return Ok(true),
                Err(Error::Inactive) => return Ok(false),
                Err(_) => return Err("invalid file command"),
                Ok(()) => {}
            }
            if self.files.pending.take().is_none() {
                self.closing = false;
            }
            if self.files.request.is_none() {
                self.files.request = self.files.review.poll(ui, std::time::Instant::now());
            }
        }
        if let Some(request) = self.files.request.take() {
            self.tx
                .try_send(request)
                .map_err(|_| "file coordinator unavailable")?;
            self.busy = true;
            self.files.in_flight = true;
        }
        Ok(true)
    }
}
