//! Headless, in-memory proposal review. The host alone owns the live document.
//! No path, workspace handle, save or command capability crosses this boundary.
mod provider;
pub use provider::{Call, Frame, Part, Provider, Request, Scripted};

use crate::{Document, Edit, EditError, Snapshot};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_TURNS: usize = 8;
pub const MAX_FRAMES: usize = 1024;
pub const MAX_GOAL_BYTES: usize = 4096;
pub const MAX_SELECTION_BYTES: usize = 64 * 1024;
pub const MAX_REPLACEMENT_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

/// An attempt in this process. Retries always get a new identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunId(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnId {
    pub run: RunId,
    pub number: usize,
}

/// Host-assigned identity of one immutable candidate in a specific run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProposalId(RunId, usize);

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
    InvalidRange,
    StaleDocument,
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
    IdExhausted,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidGoal => "Enter a nonempty goal without NUL bytes.",
            Self::InvalidRange => "Select a valid UTF-8 range without NUL bytes.",
            Self::StaleDocument => "The document or revision changed. Start a new review.",
            Self::OutOfScope => "The proposed change exceeds the approved selection.",
            Self::InvalidCall => "The edit request has invalid arguments.",
            Self::Incomplete => "The provider ended the response without completing it.",
            Self::Interrupted => "The response stream was interrupted.",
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
            Self::IdExhausted => "A new run or revision identifier is unavailable.",
        })
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Running,
    Reviewing,
    Explained,
    Accepted,
    Rejected,
    Cancelled,
    Failed(Failure),
}

/// Metadata only. Read accumulated display text separately with [Run::text].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Requested(TurnId),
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
pub struct Run<P> {
    id: RunId,
    base: Snapshot,
    range: Range<usize>,
    goal: String,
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
        static NEXT: AtomicU64 = AtomicU64::new(1);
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
            id: RunId(id),
            base: base.clone(),
            range,
            goal: goal.to_owned(),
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

    fn step(&mut self) -> Result<Event, Failure> {
        if self.frames == MAX_FRAMES {
            return Err(Failure::FrameLimit);
        }
        let Some(sequence) = self.next_sequence else {
            if self.turns == MAX_TURNS {
                return Err(Failure::TurnLimit);
            }
            self.turns += 1;
            let turn = TurnId {
                run: self.id,
                number: self.turns,
            };
            self.provider.begin(Request {
                turn,
                goal: &self.goal,
                document: self.base.id(),
                revision: self.base.revision(),
                range: self.range.clone(),
                selection: &self.base.text()[self.range.clone()],
                previous: self.previous,
            });
            self.next_sequence = Some(0);
            return Ok(Event::Requested(turn));
        };
        self.frames += 1;
        let frame = self.provider.pull().ok_or(Failure::Interrupted)?;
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
            Part::Complete => self.complete(),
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

    fn complete(&mut self) -> Result<Event, Failure> {
        self.next_sequence = None;
        let Some(edit) = self.pending.take() else {
            if let Some(candidate) = self.completed.last() {
                self.state = State::Reviewing;
                return Ok(Event::Reviewing(candidate.receipt.proposal));
            }
            if self.text.trim().is_empty() {
                return Err(Failure::Incomplete);
            }
            self.state = State::Explained;
            return Ok(Event::Explained);
        };
        let call = edit.call;
        let text = edit.text.ok_or(Failure::Incomplete)?;
        if text.len() != call.bytes {
            return Err(Failure::Incomplete);
        }
        if let Some(old) = self
            .completed
            .iter()
            .find(|old| old.receipt.call == call.id)
        {
            if call != old.call || text != old.text {
                return Err(Failure::ReusedCallId);
            }
            self.previous = Some(old.receipt);
            return Ok(Event::Reused(old.receipt));
        }
        if self.base.text()[call.range.clone()] == text {
            return Err(Failure::NoChange);
        }
        self.proposals += 1;
        let receipt = Receipt {
            call: call.id,
            proposal: ProposalId(self.id, self.proposals),
        };
        self.completed.push(Completed {
            call,
            text,
            receipt,
        });
        self.previous = Some(receipt);
        Ok(Event::Proposed(receipt))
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

    fn reviewed(&self, id: ProposalId) -> Result<Preview<'_>, Failure> {
        let review = self.preview().ok_or(Failure::NotReviewing)?;
        if id != review.id {
            return Err(Failure::WrongProposal);
        }
        Ok(review)
    }

    /// Developer action only. Document::apply checks identity and revision
    /// in the same exclusive borrow as the undoable edit. No save is issued.
    pub fn accept(&mut self, id: ProposalId, document: &mut Document) -> Result<(), Failure> {
        let review = self.reviewed(id)?;
        if let Err(error) = document.apply(&self.base, &[Edit::new(review.range, review.after)]) {
            let reason = match error {
                EditError::WrongDocument | EditError::StaleRevision => Failure::StaleDocument,
                EditError::RevisionExhausted => Failure::IdExhausted,
                _ => Failure::InvalidCall,
            };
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

    fn finish(&mut self, state: State) {
        self.pending = None;
        self.completed.clear();
        self.previous = None;
        self.state = state;
    }
}
