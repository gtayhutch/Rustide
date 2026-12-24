//! Headless, in-memory proposal review. The host alone owns the live document.
//! No path, workspace handle, save or command capability crosses this boundary.
mod context;
mod meter;
mod provider;
pub mod responses;
pub use context::{Change, History, MAX_INSTRUCTION_BYTES, MAX_INSTRUCTIONS, MAX_SUMMARY_BYTES};
pub use meter::{Limits, MAX_CONTEXT_BYTES, Meter, Pause, Price, Source, Usage};
pub use provider::{Call, Frame, Part, Provider, Request, Scripted};

use crate::{Document, Edit, EditError, Snapshot};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const MAX_TURNS: usize = 8;
pub const MAX_FRAMES: usize = 1024;
pub const MAX_GOAL_BYTES: usize = 4096;
pub const MAX_SELECTION_BYTES: usize = 64 * 1024;
pub const MAX_REPLACEMENT_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

/// In-memory runs use a process counter. Workspace runs also bind the
/// private store and its durable sequence before any request can start.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct RunId {
    local: u64,
    #[cfg(feature = "local-files")]
    attempt: Option<([u8; 16], u64)>,
}

// Diagnostics must not reveal the identity of a private recovery file.
impl std::fmt::Debug for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RunId").field(&self.local).finish()
    }
}

#[cfg(feature = "local-files")]
impl RunId {
    /// Workspace-local label for display. This number grants no authority.
    pub fn attempt_number(self) -> Option<u64> {
        self.attempt.map(|(_, number)| number)
    }

    pub(crate) fn attempt_key(self) -> Option<([u8; 16], u64)> {
        self.attempt
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnId {
    pub run: RunId,
    pub number: usize,
}

/// Host-assigned identity of one immutable candidate in a specific run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProposalId(RunId, usize);

impl ProposalId {
    /// The attempt that owns this immutable candidate.
    pub fn run(self) -> RunId {
        self.0
    }
}

/// A completed call has exactly one result. Replays receive this same value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Receipt {
    call: u64,
    proposal: ProposalId,
}

impl Receipt {
    pub fn call(self) -> u64 {
        self.call
    }
    pub fn proposal(self) -> ProposalId {
        self.proposal
    }
}

/// Short-lived view for the developer. Neither side is diagnostic output.
pub struct Preview<'a> {
    pub id: ProposalId,
    pub document: crate::DocumentId,
    pub revision: u64,
    pub range: Range<usize>,
    pub before: &'a str,
    pub after: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    InvalidGoal,
    InvalidInstruction,
    TurnInProgress,
    InvalidHistory,
    InvalidLimits,
    InvalidUsage,
    InvalidClock,
    InvalidRange,
    StaleDocument,
    StaleContext,
    PermissionRevoked,
    CredentialExpired,
    Http(responses::http::Rejection),
    OutOfScope,
    InvalidCall,
    Incomplete,
    Interrupted,
    Refused,
    UnsupportedAction,
    UnexpectedFrame,
    ReusedCallId,
    NoChange,
    SizeLimit,
    TurnLimit,
    FrameLimit,
    WrongProposal,
    NotRunning,
    NotReviewing,
    ApprovalExpired,
    RecoveryFailed,
    IdExhausted,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidGoal => "Enter a nonempty goal without NUL bytes.",
            Self::InvalidInstruction => "Enter a nonempty instruction without NUL bytes.",
            Self::TurnInProgress => "Send instructions between requests.",
            Self::InvalidHistory => "Only one complete, visible exchange can change per turn.",
            Self::InvalidLimits => "The requested limits exceed the harness bounds.",
            Self::InvalidUsage => "The adapter supplied invalid or duplicate usage.",
            Self::InvalidClock => "The run clock moved backwards.",
            Self::InvalidRange => "Select a valid UTF-8 range without NUL bytes.",
            Self::StaleDocument => {
                "The review no longer matches this document or revision. Compare the current revision before starting a new review."
            }
            Self::StaleContext => {
                "Review the task and selected context again before starting a new run."
            }
            Self::PermissionRevoked => "Access was revoked. Review permissions before starting again.",
            Self::CredentialExpired => "Host authorization expired. Review the account before starting again.",
            Self::OutOfScope => "The proposed change exceeds the approved selection.",
            Self::InvalidCall => "The edit request has invalid arguments.",
            Self::Incomplete => "The provider ended the response without completing it.",
            Self::Interrupted => "The response stream was interrupted.",
            Self::Http(reason) => return reason.fmt(f),
            Self::Refused => "The provider declined the request.",
            Self::UnsupportedAction => "Only an in-memory edit proposal is allowed.",
            Self::UnexpectedFrame => "The response arrived out of sequence.",
            Self::ReusedCallId => "A call identifier was reused with different arguments.",
            Self::NoChange => "The proposal would leave the selected text unchanged.",
            Self::SizeLimit => "The input or response exceeds the run's byte limit.",
            Self::TurnLimit => "The run reached its turn limit.",
            Self::FrameLimit => "The run reached its response fragment limit.",
            Self::WrongProposal => "Choose the current proposal for this run.",
            Self::NotRunning => "This run is no longer receiving responses.",
            Self::NotReviewing => "This run has no proposal ready for review.",
            Self::ApprovalExpired => "The review deadline passed. Start a new attempt.",
            Self::RecoveryFailed => "The private recovery copy could not be verified. The edit was not applied.",
            Self::IdExhausted => "A new run or revision identifier is unavailable.",
        })
    }
}

impl std::error::Error for Failure {}

pub(crate) fn edit_failure(error: EditError) -> Failure {
    match error {
        EditError::WrongDocument | EditError::StaleRevision => Failure::StaleDocument,
        EditError::RevisionExhausted => Failure::IdExhausted,
        _ => Failure::InvalidCall,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Running,
    Paused(Pause),
    Reviewing,
    Explained,
    Accepted,
    Rejected,
    Cancelled,
    Failed(Failure),
}

/// A host observation without provider text, proposed edits or approval handles.
/// The revision identifies the input, even after an accepted edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunStatus {
    pub id: RunId,
    pub document: crate::DocumentId,
    pub revision: u64,
    pub state: State,
}

/// Metadata only. Read accumulated display text separately with [Run::text].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Requested(TurnId),
    Paused(Pause),
    Usage,
    Text,
    Receiving,
    Ignored,
    Proposed(Receipt),
    Reused(Receipt),
    Reviewing(ProposalId),
    Explained,
}

struct Pending {
    call: Call,
    text: Option<String>,
}

struct Completed {
    call: Call,
    text: String,
    receipt: Receipt,
}

/// One scoped run. The last distinct call is the sole active candidate.
/// Earlier calls are retained only for exact replay checks, bounded by MAX_TURNS.
pub struct Run<P, C = Box<dyn Fn() -> Duration + Send>> {
    id: RunId,
    base: Snapshot,
    range: Range<usize>,
    goal: String,
    context: context::Context,
    budget: meter::Budget<C>,
    text_start: usize,
    provider: P,
    state: State,
    turns: usize,
    frames: usize,
    proposals: usize,
    next_sequence: Option<usize>,
    text: String,
    pending: Option<Pending>,
    completed: Vec<Completed>,
    previous: Option<Receipt>,
}

impl<P: Provider> Run<P> {
    /// Capture approved context. The provider is idle until the host advances.
    pub fn start(
        base: &Snapshot,
        range: Range<usize>,
        goal: &str,
        provider: P,
    ) -> Result<Self, Failure> {
        Self::start_limited(base, range, goal, provider, Limits::default())
    }

    /// The standard monotonic clock can move with a session to its worker.
    pub fn start_limited(
        base: &Snapshot,
        range: Range<usize>,
        goal: &str,
        provider: P,
        limits: Limits,
    ) -> Result<Self, Failure> {
        let start = Instant::now();
        Self::with_limits(
            base,
            range,
            goal,
            provider,
            limits,
            Box::new(move || start.elapsed()),
        )
    }
}

impl<P: Provider, C: Fn() -> Duration> Run<P, C> {
    /// The host supplies a monotonic elapsed time measured from this run's start.
    pub fn with_limits(
        base: &Snapshot,
        range: Range<usize>,
        goal: &str,
        provider: P,
        limits: Limits,
        clock: C,
    ) -> Result<Self, Failure> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let budget = meter::Budget::new(limits, clock)?;
        if goal.len() > MAX_GOAL_BYTES
            || base.text().len() > MAX_DOCUMENT_BYTES
            || range.len() > MAX_SELECTION_BYTES
        {
            return Err(Failure::SizeLimit);
        }
        if goal.trim().is_empty() || goal.contains('\0') {
            return Err(Failure::InvalidGoal);
        }
        let selected = base
            .text()
            .get(range.clone())
            .ok_or(Failure::InvalidRange)?;
        if selected.contains('\0') {
            return Err(Failure::InvalidRange);
        }
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Failure::IdExhausted)?;
        Ok(Self {
            id: RunId {
                local: id,
                #[cfg(feature = "local-files")]
                attempt: None,
            },
            base: base.clone(),
            range,
            goal: goal.to_owned(),
            context: context::Context::default(),
            budget,
            text_start: 0,
            provider,
            state: State::Running,
            turns: 0,
            frames: 0,
            proposals: 0,
            next_sequence: None,
            text: String::new(),
            pending: None,
            completed: Vec::new(),
            previous: None,
        })
    }

    pub fn id(&self) -> RunId {
        self.id
    }

    pub fn status(&self) -> RunStatus {
        RunStatus {
            id: self.id,
            document: self.base.id(),
            revision: self.base.revision(),
            state: self.state,
        }
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn base_revision(&self) -> u64 {
        self.base.revision()
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn bind_attempt(mut self, store: [u8; 16], number: u64) -> Self {
        self.id.attempt = Some((store, number));
        self
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn turns(&self) -> usize {
        self.turns
    }
    /// Distinct successful proposals, including superseded or dismissed ones.
    pub fn proposals(&self) -> usize {
        self.proposals
    }
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Host action at a request boundary. Instructions are append-only.
    pub fn instruct(&mut self, instruction: &str) -> Result<(), Failure> {
        if self.state != State::Running {
            return Err(Failure::NotRunning);
        }
        if self.next_sequence.is_some() {
            return Err(Failure::TurnInProgress);
        }
        self.context.instruct(instruction)
    }

    pub fn instructions(&self) -> &[String] {
        &self.context.instructions
    }
    pub fn history(&self) -> &[History] {
        &self.context.history
    }
    pub fn changes(&self) -> &[Change] {
        &self.context.changes
    }
    pub fn meter(&self) -> Meter {
        self.budget.meter
    }
    pub fn context_bytes(&self) -> usize {
        self.goal.len() + self.range.len() + self.context.bytes()
    }

    fn pause(&mut self, reason: Pause) -> Event {
        self.finish(State::Paused(reason));
        Event::Paused(reason)
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn needs_request(&self) -> bool {
        self.state == State::Running && self.next_sequence.is_none()
    }

    /// Pull one bounded event. Check the current host snapshot between pulls.
    pub fn advance(&mut self, live: &Snapshot) -> Result<Event, Failure> {
        if self.state != State::Running {
            return Err(Failure::NotRunning);
        }
        let result = if live.id() != self.base.id() || live.revision() != self.base.revision() {
            Err(Failure::StaleDocument)
        } else {
            self.step()
        };
        if let Err(reason) = result {
            self.finish(State::Failed(reason));
        }
        result
    }

    /// Convenience for synchronous scripted providers. Stops before approval.
    pub fn drive(&mut self, live: &Snapshot) -> Result<State, Failure> {
        while self.state == State::Running {
            self.advance(live)?;
        }
        Ok(self.state)
    }

    fn request(&mut self) -> Result<Event, Failure> {
        if self.turns == self.budget.limits.turns {
            return Err(Failure::TurnLimit);
        }
        let context_bytes = self.context_bytes();
        if context_bytes > self.budget.limits.context_bytes {
            return Ok(self.pause(Pause::ContextLimit));
        }
        let turn = TurnId {
            run: self.id,
            number: self.turns + 1,
        };
        let price = self.provider.price(turn);
        if self.budget.expired()? {
            return Ok(self.pause(Pause::TimeLimit));
        }
        if let Err(reason) = self.budget.reserve(price) {
            return Ok(self.pause(reason));
        }
        self.turns += 1;
        self.text_start = self.text.len();
        self.provider.begin(Request {
            turn,
            goal: &self.goal,
            instructions: &self.context.instructions,
            history: &self.context.history,
            limits: self.budget.limits,
            meter: self.budget.meter,
            context_bytes,
            document: self.base.id(),
            revision: self.base.revision(),
            range: self.range.clone(),
            selection: &self.base.text()[self.range.clone()],
            previous: self.previous,
        });
        self.next_sequence = Some(0);
        if self.budget.expired()? {
            return Ok(self.pause(Pause::TimeLimit));
        }
        Ok(Event::Requested(turn))
    }

    fn step(&mut self) -> Result<Event, Failure> {
        if self.budget.expired()? {
            return Ok(self.pause(Pause::TimeLimit));
        }
        if self.frames == MAX_FRAMES {
            return Err(Failure::FrameLimit);
        }
        let Some(sequence) = self.next_sequence else {
            return self.request();
        };
        self.frames += 1;
        let frame = self.provider.pull();
        if self.budget.expired()? {
            return Ok(self.pause(Pause::TimeLimit));
        }
        let frame = frame.ok_or(Failure::Interrupted)?;
        if frame.turn.run != self.id || frame.turn.number < self.turns {
            return Ok(Event::Ignored);
        }
        if frame.turn.number > self.turns || frame.sequence > sequence {
            return Err(Failure::UnexpectedFrame);
        }
        if frame.sequence < sequence {
            return Ok(Event::Ignored);
        }
        self.next_sequence = Some(sequence + 1);
        match frame.part {
            Part::Text(text) => {
                if text.len() > MAX_TEXT_BYTES - self.text.len() {
                    return Err(Failure::SizeLimit);
                }
                self.text.push_str(&text);
                Ok(Event::Text)
            }
            Part::ProposeEdit(call) => {
                self.validate(&call)?;
                self.pending = Some(Pending { call, text: None });
                Ok(Event::Receiving)
            }
            Part::Replacement(chunk) => {
                let edit = self.pending.as_mut().ok_or(Failure::InvalidCall)?;
                let text = edit.text.get_or_insert_with(String::new);
                if chunk.len() > edit.call.bytes - text.len() || chunk.contains('\0') {
                    return Err(Failure::InvalidCall);
                }
                text.push_str(&chunk);
                Ok(Event::Receiving)
            }
            Part::Revise { turn, summary } => {
                self.context.stage(turn, summary)?;
                Ok(Event::Receiving)
            }
            Part::Usage(usage) => {
                self.budget.report(usage)?;
                if let (Some(spent), Some(cap)) =
                    (self.meter().cost_micros, self.budget.limits.cost_micros)
                    && spent > cap
                {
                    return Ok(self.pause(Pause::CostLimit));
                }
                Ok(Event::Usage)
            }
            Part::Complete => {
                self.budget.settle();
                self.complete(frame.turn)
            }
            Part::Interrupted => Err(Failure::Interrupted),
            Part::Refused => Err(Failure::Refused),
            Part::UnsupportedAction => Err(Failure::UnsupportedAction),
        }
    }

    fn validate(&self, call: &Call) -> Result<(), Failure> {
        if self.pending.is_some() || call.id == 0 {
            return Err(Failure::InvalidCall);
        }
        if call.document != self.base.id() || call.revision != self.base.revision() {
            return Err(Failure::StaleDocument);
        }
        if call.range.start < self.range.start || call.range.end > self.range.end {
            return Err(Failure::OutOfScope);
        }
        let before = self
            .base
            .text()
            .get(call.range.clone())
            .ok_or(Failure::InvalidRange)?;
        if call.bytes > MAX_REPLACEMENT_BYTES
            || self.base.text().len() - before.len() + call.bytes > MAX_DOCUMENT_BYTES
        {
            return Err(Failure::SizeLimit);
        }
        Ok(())
    }

    fn complete(&mut self, turn: TurnId) -> Result<Event, Failure> {
        self.next_sequence = None;
        // The protected prefix fit before dispatch and cannot change mid-turn.
        let remaining = self.budget.limits.context_bytes - self.goal.len() - self.range.len();
        let Some(edit) = self.pending.take() else {
            if self.completed.is_empty() && self.text.trim().is_empty() {
                return Err(Failure::Incomplete);
            }
            if !self.context.commit(None, remaining) {
                return Ok(self.pause(Pause::ContextLimit));
            }
            if let Some(candidate) = self.completed.last() {
                return Ok(self.enter_review(candidate.receipt.proposal));
            }
            self.state = State::Explained;
            return Ok(Event::Explained);
        };
        let call = edit.call;
        let text = edit.text.ok_or(Failure::Incomplete)?;
        if text.len() != call.bytes {
            return Err(Failure::Incomplete);
        }
        let existing = self
            .completed
            .iter()
            .find(|old| old.receipt.call == call.id);
        let receipt = if let Some(old) = existing {
            if call != old.call || text != old.text {
                return Err(Failure::ReusedCallId);
            }
            old.receipt
        } else {
            if self.base.text()[call.range.clone()] == text {
                return Err(Failure::NoChange);
            }
            Receipt {
                call: call.id,
                proposal: ProposalId(self.id, self.proposals + 1),
            }
        };
        let exchange = History::Exchange {
            turn,
            text: self.text[self.text_start..].to_owned(),
            call: call.clone(),
            replacement: text.clone(),
            receipt,
        };
        if !self.context.commit(Some(exchange), remaining) {
            return Ok(self.pause(Pause::ContextLimit));
        }
        self.previous = Some(receipt);
        if existing.is_some() {
            return Ok(Event::Reused(receipt));
        }
        self.proposals += 1;
        self.completed.push(Completed {
            call,
            text,
            receipt,
        });
        Ok(Event::Proposed(receipt))
    }

    fn enter_review(&mut self, proposal: ProposalId) -> Event {
        self.state = State::Reviewing;
        Event::Reviewing(proposal)
    }

    pub fn preview(&self) -> Option<Preview<'_>> {
        if self.state != State::Reviewing {
            return None;
        }
        let candidate = self.completed.last()?;
        let range = candidate.call.range.clone();
        Some(Preview {
            id: candidate.receipt.proposal,
            document: self.base.id(),
            revision: self.base.revision(),
            before: &self.base.text()[range.clone()],
            after: &candidate.text,
            range,
        })
    }

    pub(crate) fn reviewed(&self, id: ProposalId) -> Result<Preview<'_>, Failure> {
        let review = self.preview().ok_or(Failure::NotReviewing)?;
        if id != review.id {
            return Err(Failure::WrongProposal);
        }
        Ok(review)
    }

    /// Developer action only. Document::apply checks identity and revision
    /// in the same exclusive borrow as the undoable edit. No save is issued.
    pub fn accept(&mut self, id: ProposalId, document: &mut Document) -> Result<(), Failure> {
        self.accept_if(
            id,
            || Ok(()),
            |base, edit| document.apply(base, &[edit]).map_err(edit_failure),
        )
    }

    // The session can publish a protected edit here without granting
    // its provider any file or journal access. Acceptance is the last step.
    pub(crate) fn accept_if(
        &mut self,
        id: ProposalId,
        approve: impl FnOnce() -> Result<(), Failure>,
        apply: impl FnOnce(&Snapshot, Edit<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        self.reviewed(id)?;
        // Include time spent reviewing and checking the disk binding.
        match self.budget.expired() {
            Ok(false) => {}
            Ok(true) => {
                self.finish(State::Paused(Pause::TimeLimit));
                return Err(Failure::ApprovalExpired);
            }
            Err(reason) => {
                self.finish(State::Failed(reason));
                return Err(reason);
            }
        }
        // The clock is host code. Claim permission after its last callback.
        if let Err(reason) = approve() {
            self.finish(State::Failed(reason));
            return Err(reason);
        }
        let review = self.reviewed(id)?;
        if let Err(reason) = apply(&self.base, Edit::new(review.range, review.after)) {
            self.finish(State::Failed(reason));
            return Err(reason);
        }
        self.finish(State::Accepted);
        Ok(())
    }

    pub fn reject(&mut self, id: ProposalId) -> Result<(), Failure> {
        self.reviewed(id)?;
        self.finish(State::Rejected);
        Ok(())
    }

    pub fn cancel(&mut self) {
        if matches!(self.state, State::Running | State::Reviewing) {
            self.finish(State::Cancelled);
        }
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn interrupt(&mut self) {
        if matches!(self.state, State::Running | State::Reviewing) {
            self.finish(State::Failed(Failure::Interrupted));
        }
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn invalidate(&mut self) {
        if matches!(self.state, State::Running | State::Reviewing) {
            self.finish(State::Failed(Failure::StaleDocument));
        }
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn invalidate_context(&mut self) {
        if matches!(self.state, State::Running | State::Reviewing) {
            self.finish(State::Failed(Failure::StaleContext));
        }
    }

    fn finish(&mut self, state: State) {
        self.budget.settle();
        self.pending = None;
        self.completed.clear();
        self.previous = None;
        self.state = state;
    }
}
