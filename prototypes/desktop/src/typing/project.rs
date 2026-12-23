//! A single disposable project document. Only the session can approve a
//! close. A disappearing event loop never means discard.
mod storage;
#[cfg(test)]
mod tests;
use super::{
    Host, Reply, Request,
    worker::{self, NAME},
};
use crate::controls::Controls;
use rustide_editor::{
    workbench::{Error, Input, Key, RecoveryControl, TabAction, Target, TypingStatus, Workbench},
    workspace::{FileError, RecoveryWorker},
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

fn resolve(worker: &RecoveryWorker, request: Request) -> Result<Reply, &'static str> {
    match request {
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
                    let (result, input) = s.apply_editor_request(*req);
                    (
                        close && result.is_ok() && s.active_tab().is_none(),
                        close && matches!(result, Err(FileError::StaleClose)),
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
    // Loss of the window can race the last edit. Explicitly retain its
    // draft while we still have an opportunity to wait for the worker.
    worker
        .submit(|s| {
            if let Some(id) = s.active_tab() {
                s.close(
                    s.request_close(id)?,
                    rustide_editor::workspace::CloseChoice::KeepRecovery,
                )?;
            }
            Ok::<_, FileError>(())
        })
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?
        .map_err(|_| "could not verify recovery")?;
    worker.shutdown().map_err(|_| "session still open")
}

#[derive(Default)]
pub(super) struct Commands {
    pub(super) pending: Option<Key>,
    request: Option<Request>,
    in_flight: bool,
    pub(super) saving: bool,
    pub(super) closed: bool,
    pressed: bool,
}

impl Commands {
    pub(super) fn ready(&self) -> bool {
        self.request.is_some()
    }
    pub(super) fn locked(&self) -> bool {
        self.pending.is_some() || self.request.is_some() || self.in_flight || self.closed
    }
    pub(super) fn received(&mut self) {
        self.in_flight = false;
        self.saving = false;
    }

    fn collect(&mut self, ui: &mut Workbench<'_>) {
        if let Some(request) = ui.take_tab_request() {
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

    fn dispatch(&mut self, ui: &mut Workbench<'_>, input: Input) -> Result<(), Error> {
        let pending = ui.capture(input)?;
        ui.dispatch(pending)?;
        self.collect(ui);
        Ok(())
    }
}

fn shortcut(key: &Logical, keys: ModifiersState, repeat: bool) -> Option<Key> {
    if repeat || !keys.control_key() || keys.alt_key() || keys.super_key() {
        return None;
    }
    let Logical::Character(c) = key else {
        return None;
    };
    match (c.as_str(), keys.shift_key()) {
        ("s" | "S", false) => Some(Key::Save),
        ("s" | "S", true) => Some(Key::SaveCopy),
        ("d" | "D", false) => Some(Key::Compare),
        ("r" | "R", false) => Some(Key::Recovery),
        ("w" | "W" | "q" | "Q", false) => Some(Key::CloseTab),
        _ => None,
    }
}

fn modal(key: &Logical, shift: bool, repeat: bool) -> Option<Key> {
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
            WindowEvent::Focused(false)
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. } => {
                self.files.pressed = false;
                if matches!(event, WindowEvent::Focused(false)) {
                    self.files.pending = None;
                }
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
                    return true;
                }
                if ui.is_typing_view() {
                    if let Some(key) = command {
                        controls.cancel_gesture();
                        self.queue.end_run();
                        self.files.pending = Some(key);
                        return true;
                    }
                    if event.logical_key == Logical::Named(NamedKey::Escape) && !self.waiting() {
                        let _ = self.files.dispatch(ui, Input::Key(Key::Escape));
                        return true;
                    }
                    return false;
                }
                let plain = !keys.control_key() && !keys.alt_key() && !keys.super_key();
                if let Some(key) = command.or_else(|| {
                    plain
                        .then(|| modal(&event.logical_key, keys.shift_key(), event.repeat))
                        .flatten()
                }) {
                    let _ = self.files.dispatch(ui, Input::Key(key));
                } else if plain
                    && let Some(value) = event.text.as_deref()
                    && value.chars().count() == 1
                    && let Some(c) = value.chars().next().filter(|c| !c.is_control())
                {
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
                    self.files.pressed = self.files.dispatch(ui, Input::Press { x, y }).is_ok();
                    return true;
                } else if std::mem::take(&mut self.files.pressed) {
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
        if self.files.request.is_none() {
            let result = if let Some(key) = self.files.pending {
                self.files.dispatch(ui, Input::Key(key))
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
