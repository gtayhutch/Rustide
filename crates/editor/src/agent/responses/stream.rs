//! Incremental, single-output edit protocol. Nothing from an unfinished
//! response becomes a proposal, including a complete-looking text delta.
use super::{Delivery, Grant, Inbox, JsonDecoder, MAX_INPUT_TOKENS, MAX_OUTPUT_TOKENS, payload};
use crate::{Document, Edit};
mod wire;
use crate::agent::{
    Call, Event, Failure, Frame, Meter, Part, Pause, Preview, ProposalId, Run, Snapshot, Source,
    State, TurnId, Usage,
};
pub use wire::Decoder;

pub const MAX_EVENTS: usize = 1024;
pub const MAX_OUTPUT_BYTES: usize = 128 * 1024;

/// Borrowed events after validating the outer envelope, status, response ID
/// and single message/content identity. Ordinals here count normalized events,
/// not raw SSE records. Both terminal texts must match the exact delta stream.
pub enum Packet<'a> {
    Delta(&'a str),
    TextDone(&'a str),
    Completed {
        text: &'a str,
        input_tokens: u64,
        output_tokens: u64,
        cached_tokens: Option<u64>,
    },
    Refused,
    Incomplete,
    Failed,
}

#[must_use]
pub struct Stream {
    grant: Grant,
    wire: Option<Box<wire::Wire>>,
    run: Run<Inbox>,
    turn: TurnId,
    delivery: Delivery,
    received: usize,
    remaining: usize,
    output: String,
    done: bool,
}

impl Stream {
    #[cfg(feature = "local-files")]
    pub(crate) fn queued(&self) -> bool {
        self.delivery.queue.is_some()
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn run(&self) -> &Run<Inbox> {
        &self.run
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn fail(&mut self, reason: Failure) {
        if matches!(self.state(), State::Running | State::Reviewing) {
            self.run.finish(State::Failed(reason));
            self.release();
        }
    }
    pub(super) fn new(
        run: Run<Inbox>,
        turn: TurnId,
        mut delivery: Delivery,
        mut decoder: Option<Box<dyn Decoder>>,
        grant: Grant,
    ) -> Self {
        if let Some(queue) = &mut delivery.queue {
            queue.progress = run.meter().elapsed;
            // All queued input passes the built-in event checks.
            decoder = Some(Box::<JsonDecoder>::default());
        }
        Self {
            grant,
            wire: decoder.map(wire::Wire::new),
            run,
            turn,
            delivery,
            received: 0,
            remaining: MAX_EVENTS,
            output: String::new(),
            done: false,
        }
    }

    pub fn turn(&self) -> TurnId {
        self.turn
    }
    pub fn state(&self) -> State {
        self.run.state()
    }
    pub fn meter(&self) -> Meter {
        self.run.meter()
    }
    pub fn preview(&self) -> Option<Preview<'_>> {
        self.run.preview().filter(|_| !self.grant.revoked())
    }
    pub fn accept(&mut self, document: &mut Document, id: ProposalId) -> Result<(), Failure> {
        self.accept_with(id, |base, edit| {
            document
                .apply(base, &[edit])
                .map_err(crate::agent::edit_failure)
        })
    }
    pub(crate) fn accept_with(
        &mut self,
        id: ProposalId,
        apply: impl FnOnce(&Snapshot, Edit<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let result = self.run.accept_if(id, || self.grant.approve(), apply);
        if self.state() != State::Reviewing && self.state() != State::Running {
            self.grant.close();
        }
        result
    }
    pub fn reject(&mut self, id: ProposalId) -> Result<(), Failure> {
        self.run.reject(id)?;
        self.grant.close();
        Ok(())
    }

    fn release(&mut self) {
        if self.state() != State::Reviewing {
            self.grant.close();
        }
        self.wire = None;
        self.output = String::new();
        self.delivery.queue = None;
        if let Some(close) = self.delivery.close.take() {
            close();
        }
    }

    pub fn cancel(&mut self) {
        self.run.cancel();
        self.release();
    }

    fn check_permission(&mut self) -> Result<(), Failure> {
        if let Err(reason) = self.grant.check() {
            self.run.finish(State::Failed(reason));
            self.release();
            return Err(reason);
        }
        Ok(())
    }

    /// Also call from the host timer when no packets arrive.
    pub fn tick(&mut self, live: &Snapshot) -> Result<State, Failure> {
        if !matches!(self.state(), State::Running | State::Reviewing) {
            return Ok(self.state());
        }
        self.check_permission()?;
        if self.delivery.queue.as_ref().is_some_and(|q| q.cancelled()) {
            self.cancel();
            return Ok(self.state());
        }
        let check =
            if self.run.base.id() != live.id() || self.run.base.revision() != live.revision() {
                Err(Failure::StaleDocument)
            } else {
                self.run.budget.expired().and_then(|expired| {
                    if !expired && let Some(queue) = &mut self.delivery.queue {
                        queue.check_idle(self.run.meter().elapsed)?;
                    }
                    Ok(expired)
                })
            };
        self.check_permission()?;
        if let Some(queue) = &self.delivery.queue {
            if check != Ok(false) {
                queue.finish();
            }
            if queue.cancelled() {
                self.cancel();
                return Ok(self.state());
            }
        }
        match check {
            Ok(false) => {}
            Ok(true) => {
                self.run.pause(Pause::TimeLimit);
                self.release();
            }
            Err(reason) => {
                self.run.finish(State::Failed(reason));
                self.release();
                return Err(reason);
            }
        }
        Ok(self.state())
    }

    pub fn receive(
        &mut self,
        live: &Snapshot,
        turn: TurnId,
        sequence: usize,
        packet: Packet<'_>,
    ) -> Result<Event, Failure> {
        if self.state() != State::Running || self.delivery.queue.is_some() {
            return Err(Failure::NotRunning);
        }
        if let State::Paused(reason) = self.tick(live)? {
            return Ok(Event::Paused(reason));
        }
        let result = if self.wire.is_some() {
            Err(Failure::UnexpectedFrame)
        } else if self.remaining == 0 {
            Err(Failure::FrameLimit)
        } else {
            self.remaining -= 1;
            if turn != self.turn {
                return Ok(Event::Ignored);
            }
            self.consume(live, sequence, packet, false)
        };
        self.settle(result)
    }

    fn settle(&mut self, result: Result<Event, Failure>) -> Result<Event, Failure> {
        self.check_permission()?;
        if let Err(reason) = result {
            self.run.finish(State::Failed(reason));
        }
        if self.state() != State::Running {
            self.release();
            if self.state() == State::Reviewing {
                // A host close callback can withdraw permission too.
                self.check_permission()?;
            }
        }
        result
    }

    fn consume(
        &mut self,
        live: &Snapshot,
        sequence: usize,
        packet: Packet<'_>,
        wait_for_eof: bool,
    ) -> Result<Event, Failure> {
        if sequence != self.received {
            return Err(Failure::UnexpectedFrame);
        }
        self.received += 1;
        match packet {
            Packet::Delta(text) if !self.done => {
                if text.len() > MAX_OUTPUT_BYTES - self.output.len() {
                    return Err(Failure::SizeLimit);
                }
                self.output.push_str(text);
                Ok(Event::Receiving)
            }
            Packet::TextDone(text) if !self.done && !text.is_empty() && self.output == text => {
                self.done = true;
                Ok(Event::Receiving)
            }
            Packet::Completed {
                text,
                input_tokens,
                output_tokens,
                cached_tokens,
            } if self.done && self.output == text => {
                if !(1..=MAX_INPUT_TOKENS).contains(&input_tokens)
                    || !(1..=MAX_OUTPUT_TOKENS).contains(&output_tokens)
                {
                    return Err(Failure::InvalidUsage);
                }
                let usage = Usage {
                    input_tokens,
                    output_tokens,
                    cached_tokens,
                    context_tokens: None,
                    context_capacity: None,
                    cost_micros: None,
                    source: Source::Reported,
                };
                match self.forward(live, 0, Part::Usage(usage))? {
                    Event::Usage if wait_for_eof => Ok(Event::Receiving),
                    Event::Usage => self.complete(live),
                    paused @ Event::Paused(_) => Ok(paused),
                    _ => Err(Failure::UnexpectedFrame),
                }
            }
            Packet::Failed => Err(Failure::Interrupted),
            Packet::Refused => Err(Failure::Refused),
            Packet::Incomplete => Err(Failure::Incomplete),
            _ => Err(Failure::UnexpectedFrame),
        }
    }

    fn forward(&mut self, live: &Snapshot, sequence: usize, part: Part) -> Result<Event, Failure> {
        self.run.provider.0 = Some(Frame {
            turn: self.turn,
            sequence,
            part,
        });
        self.run.advance(live)
    }

    fn complete(&mut self, live: &Snapshot) -> Result<Event, Failure> {
        // An edit is a terminal structured output. No follow-up call, tool
        // receipt, provider-side history or synthetic second turn is needed.
        let replacement = payload::replacement(&self.output)?;
        let call = Call {
            id: 1,
            document: live.id(),
            revision: live.revision(),
            range: self.run.range.clone(),
            bytes: replacement.len(),
        };
        let parts = [
            Part::ProposeEdit(call),
            Part::Replacement(replacement),
            Part::Complete,
        ];
        for (sequence, part) in parts.into_iter().enumerate() {
            match self.forward(live, sequence + 1, part)? {
                Event::Proposed(receipt) => return Ok(self.run.enter_review(receipt.proposal())),
                paused @ Event::Paused(_) => return Ok(paused),
                Event::Receiving => {}
                _ => return Err(Failure::UnexpectedFrame),
            }
        }
        Err(Failure::Incomplete)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.release();
    }
}
