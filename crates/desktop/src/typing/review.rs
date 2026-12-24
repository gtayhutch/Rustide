//! A single offline review in an explicitly opened synthetic project.
//! Only the UI owns the presented offer and the one-use approval.
use super::{Host, Reply, Request, Workbench, controls::Controls};
use rustide_editor::{
    DocumentId,
    agent::{Call, Failure, Limits, Part, Scripted, Source, State, Usage},
    workbench::{
        Input, Key, SourceInput, SourcePage, SourcePosition,
        review::{Choice, Phase, Screen},
    },
    workspace::{
        FileError, RecoveryWorker, ReviewError, ReviewId, ReviewPanel, Session, Tab, ViewState,
        controls::{Action, ApprovalPrompt, Invocation, Menu, Platform, ReviewFocus},
    },
};
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{Key as Logical, ModifiersState, NamedKey},
};

const GOAL: &str = "Wait for a healthy database";
const BEFORE: &str = "service_started";
const AFTER: &str = "service_healthy";
const INTERVAL: Duration = Duration::from_millis(450);

pub(super) struct Offer {
    tab: Tab,
    range: Range<usize>,
    position: SourcePosition,
}

pub(super) enum Op {
    Open(DocumentId, u64, SourcePosition, bool),
    Start(Offer),
    Advance(ReviewId, usize),
    Cancel(ReviewId),
    Decide(ReviewFocus, Action),
    Apply(ApprovalPrompt),
    Leave { cancel: Option<DocumentId> },
}

#[derive(Default)]
enum Handle {
    #[default]
    None,
    Offer(Offer),
    Live(ReviewId, usize),
    Review(Box<ReviewPanel>),
    Confirm(ApprovalPrompt),
}

pub(crate) struct Report {
    screen: Option<Screen>,
    handle: Handle,
    page: Option<Box<SourcePage>>,
}

impl Report {
    fn new(phase: Phase) -> Self {
        Self {
            screen: Some(Screen::new(phase, GOAL)),
            handle: Handle::None,
            page: None,
        }
    }
}

fn scope(text: &str, position: SourcePosition) -> Option<Range<usize>> {
    let selected = position.selection();
    if !selected.is_empty() {
        return (text.get(selected.clone())? == BEFORE).then_some(selected);
    }
    // Never infer a choice among multiple occurrences. Only the token is shared.
    if text.len() > 64 * 1024 {
        return None;
    }
    let mut matches = text.match_indices(BEFORE);
    let (start, _) = matches.next()?;
    let end = start + BEFORE.len();
    if matches.next().is_some()
        || text[..start].rsplit(['\r', '\n']).next()?.trim() != "condition:"
        || !text[end..].split(['\r', '\n']).next()?.trim().is_empty()
    {
        return None;
    }
    Some(start..end)
}

fn script(offer: &Offer) -> Vec<Part> {
    let call = Call {
        id: 1,
        document: offer.tab.id(),
        revision: offer.tab.revision(),
        range: offer.range.clone(),
        bytes: AFTER.len(),
    };
    let usage = Usage {
        input_tokens: 12,
        output_tokens: 5,
        cached_tokens: None,
        context_tokens: None,
        context_capacity: None,
        cost_micros: Some(0),
        source: Source::Estimated,
    };
    let mut parts = Vec::new();
    for _ in 0..2 {
        // Replay the tool receipt in the second turn, without a second candidate.
        parts.extend([
            Part::ProposeEdit(call.clone()),
            Part::Replacement(AFTER.into()),
            Part::Usage(usage),
            Part::Complete,
        ]);
    }
    parts.extend([Part::Usage(usage), Part::Complete]);
    parts
}

// Ten fragments plus one request for each of the three turns.
const STEPS: usize = 13;

fn display(panel: ReviewPanel, step: usize) -> Result<Report, ReviewError> {
    let phase = match panel.state {
        State::Running => Phase::Running,
        State::Reviewing => Phase::Ready,
        State::Accepted => Phase::Applied,
        State::Rejected => Phase::Rejected,
        State::Cancelled => Phase::Cancelled,
        State::Failed(Failure::StaleDocument) => Phase::Outdated,
        _ => Phase::Failed,
    };
    let mut screen = Screen::new(phase, GOAL);
    let count = |n: Option<u64>| n.map_or_else(|| "–".into(), |n| n.to_string());
    screen.usage = format!(
        "Turn {}    ·    {} in / {} out tokens (simulated)    ·    $0.00",
        panel.turns,
        count(panel.meter.input_tokens),
        count(panel.meter.output_tokens)
    );
    let handle = match phase {
        Phase::Running => {
            screen.original = BEFORE.into();
            screen.total = STEPS;
            screen.step = step;
            Handle::Live(panel.id, step)
        }
        Phase::Ready => {
            let diff = panel.diff.as_ref().ok_or(ReviewError::Stale)?;
            let rows = diff.rows();
            let [row] = rows.as_slice() else {
                return Err(ReviewError::Stale);
            };
            let before = row.before.ok_or(ReviewError::Stale)?.text;
            let after = row.after.ok_or(ReviewError::Stale)?.text;
            if before != BEFORE || after != AFTER || diff.id().run() != panel.id.run {
                return Err(ReviewError::Stale);
            }
            screen.original = before.into();
            screen.proposed = after.into();
            screen.revision = diff.revision();
            screen.offset = diff.range().start;
            Handle::Review(Box::new(panel))
        }
        _ => Handle::None,
    };
    Ok(Report {
        screen: Some(screen),
        handle,
        page: None,
    })
}

fn editor_view(position: SourcePosition) -> ViewState {
    ViewState {
        anchor: position.anchor,
        cursor: position.cursor,
        top_byte: position.top_byte,
        horizontal_columns: position.horizontal_columns,
    }
}

fn perform(s: &mut Session, op: Op) -> Result<Report, ReviewError> {
    match op {
        Op::Open(doc, rev, position, fresh) => {
            let tab = s.tab(doc)?;
            if s.active_tab() != Some(doc) || tab.revision() != rev {
                return Err(ReviewError::Stale);
            }
            // Navigation is local until the next command. Keep the current
            // view even on a resumed review or a failed disk check.
            s.set_view(&tab, editor_view(position))?;
            if let Some(id) = s.tab_review(doc)? {
                match s.review_status(id)?.state {
                    State::Reviewing | State::Running => {
                        if s.file(doc)?.check_disk().is_err() {
                            s.cancel_review(id)?;
                            return Ok(Report::new(Phase::Conflict));
                        }
                        return display(s.review_panel(id)?, 0);
                    }
                    State::Failed(Failure::StaleDocument) if !fresh => {
                        return Ok(Report::new(Phase::Outdated));
                    }
                    _ => {}
                }
            }
            let file = s.file(doc)?;
            file.check_disk()?;
            let Some(range) = scope(file.document().text(), position) else {
                return Ok(Report::new(Phase::NoMatch));
            };
            let mut screen = Screen::new(Phase::Disclosure, GOAL);
            screen.original = BEFORE.into();
            screen.revision = rev;
            screen.offset = range.start;
            screen.usage = format!(
                "Revision {rev}    ·    Bytes {}..{}    ·    {} bytes    ·    No other files",
                range.start,
                range.end,
                range.len()
            );
            Ok(Report {
                screen: Some(screen),
                handle: Handle::Offer(Offer {
                    tab: s.tab(doc)?,
                    range,
                    position,
                }),
                page: None,
            })
        }
        Op::Start(offer) => {
            let document = offer.tab.id();
            if s.active_tab() != Some(document)
                || s.tab(document)?.revision() != offer.tab.revision()
                || s.file(document)?.document().text().get(offer.range.clone()) != Some(BEFORE)
            {
                return Err(ReviewError::Stale);
            }
            s.file(document)?.check_disk()?;
            s.set_view(
                &offer.tab,
                ViewState {
                    anchor: offer.range.start,
                    cursor: offer.range.end,
                    top_byte: offer.position.top_byte,
                    horizontal_columns: offer.position.horizontal_columns,
                },
            )?;
            let started = s.start_review(
                &s.tab(document)?,
                GOAL,
                Scripted::new(script(&offer)),
                Limits::default(),
            );
            // The review captures its own range. Preserve the developer's
            // caret and selection even when the disk check refuses a start.
            s.set_view(&s.tab(document)?, editor_view(offer.position))?;
            let id = started?;
            display(s.review_panel(id)?, 0)
        }
        Op::Advance(id, step) => {
            if step >= STEPS {
                s.cancel_review(id)?;
                return Ok(Report::new(Phase::Failed));
            }
            s.advance_review(id)?;
            display(s.review_panel(id)?, step + 1)
        }
        Op::Cancel(id) => {
            s.cancel_review(id)?;
            display(s.review_panel(id)?, 0)
        }
        Op::Decide(target, action) => {
            // The UI can supply this target only after presenting the comparison.
            s.focus_review(target)?;
            let controls = s.controls(Platform::Windows)?;
            let item = controls
                .menu(Menu::Review)
                .find(|i| i.action() == action)
                .ok_or(ReviewError::Stale)?;
            match s.invoke(item)? {
                Invocation::Review(panel) => display(*panel, 0),
                Invocation::Approval(prompt) => {
                    let mut report = display(s.review_panel(prompt.review())?, 0)?;
                    let screen = report.screen.as_mut().ok_or(ReviewError::Stale)?;
                    screen.phase = Phase::Confirm;
                    report.handle = Handle::Confirm(prompt);
                    Ok(report)
                }
                _ => Err(ReviewError::Stale),
            }
        }
        Op::Apply(prompt) => {
            let id = prompt.review();
            prompt.confirm(s)?;
            display(s.review_panel(id)?, 0)
        }
        Op::Leave { cancel } => {
            // A start or the last pull may have been in flight at close.
            // This serialized command runs before any new run or close prompt.
            if let Some(doc) = cancel
                && let Some(id) = s.tab_review(doc)?
            {
                s.cancel_review(id)?;
            }
            s.leave_review();
            Ok(Report {
                screen: None,
                handle: Handle::None,
                page: None,
            })
        }
    }
}

fn operation(s: &mut Session, op: Op) -> (Report, Option<SourceInput>) {
    // Changing review focus retires command targets, even without a file edit.
    let refresh = !matches!(op, Op::Advance(..) | Op::Cancel(_));
    let mut report = perform(s, op).unwrap_or_else(|err| {
        if refresh {
            s.leave_review();
        }
        Report::new(match err {
            ReviewError::File(FileError::Conflict(_)) => Phase::Conflict,
            ReviewError::Stale
            | ReviewError::Agent(Failure::StaleDocument)
            | ReviewError::File(FileError::StaleView) => Phase::Outdated,
            _ => Phase::Failed,
        })
    });
    if let Some(screen) = report.screen.as_mut() {
        screen.warning = s.take_review_cleanup_error().is_some();
    }
    (report, refresh.then(|| s.source_input()))
}

pub(super) fn resolve(worker: &RecoveryWorker, op: Op) -> Result<Reply, &'static str> {
    let (mut report, input) = worker
        .submit(move |s| operation(s, op))
        .map_err(|_| "review worker unavailable")?
        .recv()
        .map_err(|_| "review worker stopped")?;
    if let Some(input) = input {
        report.page = Some(Box::new(
            input
                .prepare_editor()
                .map_err(|_| "invalid review response page")?,
        ));
    }
    Ok(Reply::Agent(Box::new(report)))
}

#[derive(Default)]
pub(super) struct Controller {
    handle: Handle,
    pending: Option<Op>,
    next: Option<Instant>,
    cancelling: bool,
    asking: bool,
    dismiss_reply: bool,
}

impl Controller {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next
    }

    pub(super) fn dismiss(&mut self, ui: &mut Workbench<'_>) {
        if matches!(self.pending, Some(Op::Leave { .. })) {
            return;
        }
        let cancel = if ui.review_phase() == Some(Phase::Running) {
            ui.source_identity().map(|(doc, _)| doc)
        } else {
            None
        };
        let leave = self.asking || matches!(self.handle, Handle::Confirm(_));
        *self = Self::default();
        if leave || cancel.is_some() {
            self.pending = Some(Op::Leave { cancel })
        }
        if ui.review_phase().is_some() {
            ui.show_review(None);
        }
    }

    pub(super) fn choose(&mut self, choice: Choice, ui: &mut Workbench<'_>) {
        if choice == Choice::Back {
            self.dismiss(ui);
            return;
        }
        self.next = None;
        self.pending = match (choice, std::mem::take(&mut self.handle)) {
            (Choice::Open | Choice::Fresh, _) => {
                let Some((doc, rev)) = ui.source_identity() else {
                    return;
                };
                let Some(pos) = ui.source_position() else {
                    return;
                };
                Some(Op::Open(doc, rev, pos, choice == Choice::Fresh))
            }
            (Choice::Run, Handle::Offer(offer)) => {
                ui.show_review(Some(Screen::new(Phase::Running, GOAL)));
                Some(Op::Start(offer))
            }
            (Choice::Cancel, Handle::Live(id, _)) => Some(Op::Cancel(id)),
            (Choice::Cancel, Handle::None) => {
                // A pull (even the last one) can already be on the worker.
                self.cancelling = true;
                return;
            }
            (Choice::Reject | Choice::Accept, Handle::Review(panel)) => {
                self.asking = choice == Choice::Accept;
                let action = if self.asking {
                    Action::AcceptProposal
                } else {
                    Action::RejectProposal
                };
                Some(Op::Decide(panel.focus_target(), action))
            }
            (Choice::Apply, Handle::Confirm(prompt)) => Some(Op::Apply(prompt)),
            _ => None,
        };
    }

    pub(super) fn poll(&mut self, ui: &Workbench<'_>, now: Instant) -> Option<Request> {
        if let Some(op) = self.pending.take() {
            return Some(Request::Agent(Box::new(op)));
        }
        if self.next.is_some_and(|at| now >= at) {
            if ui.awaiting_release() {
                self.next = Some(now + INTERVAL);
                return None;
            }
            self.next = None;
            if let Handle::Live(id, step) = std::mem::take(&mut self.handle) {
                return Some(Request::Agent(Box::new(Op::Advance(id, step))));
            }
        }
        None
    }

    pub(super) fn receive(&mut self, report: Report, ui: &mut Workbench<'_>, closing: bool) {
        if let Some(page) = report.page {
            ui.set_source(*page)
        }
        self.asking = false;
        if closing || std::mem::take(&mut self.dismiss_reply) {
            ui.show_review(None);
            return;
        }
        if std::mem::take(&mut self.cancelling) {
            let live = match &report.handle {
                Handle::Live(id, _) => Some(*id),
                Handle::Review(panel) => Some(panel.id),
                _ => None,
            };
            if let Some(id) = live {
                self.pending = Some(Op::Cancel(id));
                ui.show_review(Some(Screen::new(Phase::Running, GOAL)));
                return;
            }
        }
        if matches!(report.handle, Handle::Live(..)) {
            self.next = Some(Instant::now() + INTERVAL);
        }
        self.handle = report.handle;
        ui.show_review(report.screen);
    }
}

impl Host {
    pub(super) fn review_input(
        &mut self,
        event: &WindowEvent,
        controls: &mut Controls,
        ui: &mut Workbench<'_>,
    ) -> bool {
        let Some(phase) = ui.review_phase() else {
            return false;
        };
        if matches!(
            event,
            WindowEvent::Focused(false)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) && (self.files.review.asking || matches!(phase, Phase::Confirm | Phase::Disclosure))
        {
            let ignore = self.busy;
            self.files.review.dismiss(ui);
            self.files.review.dismiss_reply = ignore;
            return false;
        }
        let key = match event {
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed && !event.repeat => {
                let keys = controls.keys;
                if keys == ModifiersState::CONTROL
                    && event.logical_key == Logical::Named(NamedKey::Enter)
                {
                    Some(Input::Key(Key::Agent(Choice::Accept)))
                } else if !keys.intersects(
                    ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER,
                ) {
                    super::project::modal(&event.logical_key, keys.shift_key(), false)
                        .map(Input::Key)
                } else {
                    None
                }
            }
            WindowEvent::KeyboardInput { .. }
            | WindowEvent::Ime(_)
            | WindowEvent::MouseWheel { .. } => None,
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = controls.point(ui).unwrap_or((u32::MAX, u32::MAX));
                // Only cancellation acts on press. A worker reply can repaint
                // the progress bar between press and release.
                let cancel = rustide_editor::workbench::Target::Command(Key::Agent(Choice::Cancel));
                Some(
                    if phase == Phase::Running
                        && *state == ElementState::Pressed
                        && ui.frame().hit(x, y) == Some(cancel)
                    {
                        Input::Activate(cancel)
                    } else if *state == ElementState::Pressed {
                        Input::Press { x, y }
                    } else {
                        Input::Release { x, y }
                    },
                )
            }
            _ => return false,
        };
        if let Some(input) = key
            && (!self.busy && self.files.review.pending.is_none() || phase == Phase::Running)
        {
            controls.cancel_gesture();
            let _ = self.files.dispatch(ui, input);
        }
        true
    }
}
