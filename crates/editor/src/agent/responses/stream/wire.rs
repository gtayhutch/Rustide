//! One bounded framing step at a time. Require a complete, terminal event
//! and a clean transport end before exposing a candidate.
use super::{Event, Failure, Packet, Snapshot, State, Stream, TurnId};
use crate::agent::responses::{DeliveryStep, framing};

/// A trusted, nonblocking host adapter. Validate the envelope, response
/// identity, item indices, ordering and status before returning a packet.
/// Only known, inert protocol metadata may be skipped with Ok(None).
pub trait Decoder: Send {
    fn decode<'a>(&'a mut self, record: framing::Event<'a>) -> Result<Option<Packet<'a>>, Failure>;
}

pub(super) struct Wire {
    framer: framing::Framer,
    decoder: Box<dyn Decoder>,
    completed: bool,
}

impl Wire {
    pub(super) fn new(decoder: Box<dyn Decoder>) -> Box<Self> {
        Box::new(Self {
            framer: framing::Framer::default(),
            decoder,
            completed: false,
        })
    }

    fn step(
        &mut self,
        stream: &mut Stream,
        live: &Snapshot,
        input: Option<&mut &[u8]>,
    ) -> Result<Event, Failure> {
        let Some(bytes) = input else {
            self.framer.finish().map_err(|_| Failure::Interrupted)?;
            if !self.completed {
                return Err(Failure::Interrupted);
            }
            return stream.complete(live);
        };
        let Some(record) = self
            .framer
            .next(bytes)
            .map_err(|_| Failure::UnexpectedFrame)?
        else {
            return Ok(Event::Receiving);
        };
        if self.completed {
            return Err(Failure::UnexpectedFrame);
        }
        let Some(packet) = self
            .decoder
            .decode(record)
            .map_err(|_| Failure::UnexpectedFrame)?
        else {
            return Ok(Event::Ignored);
        };
        stream.remaining = stream.remaining.checked_sub(1).ok_or(Failure::FrameLimit)?;
        self.completed = matches!(packet, Packet::Completed { .. });
        stream.consume(live, stream.received, packet, true)
    }
}

impl Stream {
    /// Consume at most one queued chunk or event. Never wait for input.
    /// Poll again from the host, including during producer silence.
    pub fn poll(&mut self, live: &Snapshot) -> Result<DeliveryStep, Failure> {
        if self.state() != State::Running || self.delivery.queue.is_none() {
            return Err(Failure::NotRunning);
        }
        match self.tick(live)? {
            State::Cancelled => return Ok(DeliveryStep::Cancelled),
            State::Paused(pause) => return Ok(DeliveryStep::Event(Event::Paused(pause))),
            _ => {}
        }
        let mut queue = self.delivery.queue.take().ok_or(Failure::NotRunning)?;
        let step = queue.step(self.meter().elapsed, |input| self.decode_bytes(live, input));
        if step.is_err() || self.state() != State::Running {
            queue.finish();
        }
        if queue.cancelled() {
            self.check_permission()?;
            // An inner clock sample may already have paused or failed the
            // run. Keep the panel and card consistent with the winning stop.
            self.run.finish(State::Cancelled);
            self.release();
            return Ok(DeliveryStep::Cancelled);
        }
        self.delivery.queue = Some(queue);
        match step {
            Ok(DeliveryStep::Event(event)) => self.settle(Ok(event)).map(DeliveryStep::Event),
            Ok(other) => Ok(other),
            Err(reason) => self.settle(Err(reason)).map(DeliveryStep::Event),
        }
    }

    /// Supply Some for a bounded read, resubmitting the unconsumed suffix.
    /// Supply None only at verified, clean EOF. A transport error must
    /// interrupt the attempt even when the last record looked complete.
    pub fn receive_bytes(
        &mut self,
        live: &Snapshot,
        turn: TurnId,
        input: Option<&mut &[u8]>,
    ) -> Result<Event, Failure> {
        if self.state() != State::Running || self.delivery.queue.is_some() {
            return Err(Failure::NotRunning);
        }
        if let State::Paused(reason) = self.tick(live)? {
            return Ok(Event::Paused(reason));
        }
        if turn != self.turn {
            return Err(Failure::StaleContext);
        }
        let result = self.decode_bytes(live, input);
        self.settle(result)
    }

    fn decode_bytes(
        &mut self,
        live: &Snapshot,
        input: Option<&mut &[u8]>,
    ) -> Result<Event, Failure> {
        let mut wire = self.wire.take().ok_or(Failure::UnexpectedFrame)?;
        let result = wire.step(self, live, input);
        self.wire = Some(wire);
        result
    }
}
