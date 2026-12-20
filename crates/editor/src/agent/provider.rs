//! Typed, pull-based provider boundary. Content-bearing inputs deliberately
//! have no Debug implementation. A provider never receives a whole snapshot.

use super::{History, Limits, Meter, Price, Receipt, TurnId, Usage};
use crate::DocumentId;
use std::ops::Range;

/// One host-authorized turn. All offsets refer to the captured document.
#[derive(Clone)]
pub struct Request<'a> {
    pub turn: TurnId,
    pub goal: &'a str,
    pub instructions: &'a [String],
    pub history: &'a [History],
    pub limits: Limits,
    pub meter: Meter,
    pub context_bytes: usize,
    pub document: DocumentId,
    pub revision: u64,
    pub range: Range<usize>,
    pub selection: &'a str,
    /// Result of the immediately preceding tool turn, if any.
    pub previous: Option<Receipt>,
}

/// The only available action. Deletion requires a zero byte count and
/// an explicit empty replacement fragment.
#[derive(Clone, Eq, PartialEq)]
pub struct Call {
    pub id: u64,
    pub document: DocumentId,
    pub revision: u64,
    pub range: Range<usize>,
    pub bytes: usize,
}

/// One normalized fragment. Only Complete closes a response successfully.
pub enum Part {
    Text(String),
    ProposeEdit(Call),
    Replacement(String),
    /// Replace a whole visible exchange with untrusted text, or prune it.
    Revise {
        turn: TurnId,
        summary: Option<String>,
    },
    /// Trusted adapter metadata only. Never parse usage from model text.
    Usage(Usage),
    Complete,
    Refused,
    UnsupportedAction,
    Interrupted,
}

/// Sequence numbers start at zero for each turn.
pub struct Frame {
    pub turn: TurnId,
    pub sequence: usize,
    pub part: Part,
}

/// Trusted host adapter for bounded, synchronous offline fixtures. Each pull
/// produces at most one fragment. End of input implies interruption.
pub trait Provider {
    /// Local, side-effect-free estimate. A missing quote fails closed under a cap.
    fn price(&self, _turn: TurnId) -> Price {
        Price::Unknown
    }

    fn begin(&mut self, request: Request<'_>);
    fn pull(&mut self) -> Option<Frame>;
}

impl<P: Provider + ?Sized> Provider for Box<P> {
    fn price(&self, turn: TurnId) -> Price {
        (**self).price(turn)
    }

    fn begin(&mut self, request: Request<'_>) {
        (**self).begin(request);
    }

    fn pull(&mut self) -> Option<Frame> {
        (**self).pull()
    }
}

/// Consume a deterministic script lazily. The host assigns its run and turns.
pub struct Scripted<I> {
    parts: I,
    turn: Option<TurnId>,
    sequence: usize,
}

impl<I: Iterator<Item = Part>> Scripted<I> {
    pub fn new(script: impl IntoIterator<Item = Part, IntoIter = I>) -> Self {
        Self {
            parts: script.into_iter(),
            turn: None,
            sequence: 0,
        }
    }
}

impl<I: Iterator<Item = Part>> Provider for Scripted<I> {
    fn price(&self, _turn: TurnId) -> Price {
        Price::Free
    }

    fn begin(&mut self, request: Request<'_>) {
        self.turn = Some(request.turn);
        self.sequence = 0;
    }

    fn pull(&mut self) -> Option<Frame> {
        let frame = Frame {
            turn: self.turn?,
            sequence: self.sequence,
            part: self.parts.next()?,
        };
        self.sequence = self.sequence.checked_add(1)?;
        if matches!(
            frame.part,
            Part::Complete | Part::Refused | Part::Interrupted | Part::UnsupportedAction
        ) {
            self.turn = None;
        }
        Some(frame)
    }
}
