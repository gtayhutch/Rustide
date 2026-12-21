use super::*;
#[path = "reader/tests.rs"]
mod tests;

use super::super::flow::*;
use std::io::{ErrorKind, Read};

const FRAMING: Failure = Failure::Http(Rejection::Framing);

// Persist offsets, never pointers into the frame storage.
struct Pending {
    start: usize,
    end: usize,
    accepted: usize,
    last: bool,
}

struct Reader {
    wire: Wire,
    body: Option<Body>,
    header: [u8; HEADER],
    payload: [u8; FRAME],
    frame: Option<Envelope>,
    filled: usize,
    pending: Option<Pending>,
    frames: usize,
    charged: usize,
    control: Control,
    stream: Window<FRAME>,
    connection: Window<CONNECTION>,
    credit: usize,
}

impl Reader {
    fn open(input: Response) -> Result<Self, Failure> {
        let wire = Wire::open(input)?;
        let mut control = Control::default();
        control.schedule(HEADER + wire.offer().len())?;
        Ok(Self {
            wire,
            body: None,
            header: [0; HEADER],
            payload: [0; FRAME],
            frame: None,
            filled: 0,
            pending: None,
            frames: 0,
            charged: 0,
            control,
            stream: Window::new(),
            connection: Window::new(),
            credit: 0,
        })
    }

    // One owner turn. The source must be nonblocking. A stall yields to
    // the host timer without granting more input or refreshing a deadline.
    fn turn(&mut self, source: &mut impl Read) -> Result<Turn, Failure> {
        let result = self.advance(source);
        if let Err(reason) = result {
            self.pending = None;
            self.frame = None;
            self.filled = 0;
            if reason == INVALID {
                self.wire.reject();
            }
            self.wire.head = None;
            self.body = None;
        }
        result
    }

    fn live(&mut self) -> Result<(), Failure> {
        match &mut self.body {
            Some(body) => match body.flush()? {
                Flow::Ready => Ok(()),
                Flow::Backpressured => Err(Failure::Http(Rejection::Backpressure)),
            },
            None => self.wire.check(),
        }
    }

    fn advance(&mut self, source: &mut impl Read) -> Result<Turn, Failure> {
        if self.pending.is_some() {
            return self.forward();
        }
        self.live()?;
        // Avoid reading ahead even when the transport could fill a larger
        // buffer. No payload bytes or next envelope share this read.
        let target = if let Some(e) = self.frame {
            &mut self.payload[..e.length]
        } else {
            if self.frames == FRAMES || PLAINTEXT - self.charged < HEADER {
                return Err(Failure::SizeLimit);
            }
            &mut self.header[..]
        };
        let limit = target.len();
        let take = (limit - self.filled).min(CHUNK_BYTES);
        let result = source.read(&mut target[self.filled..self.filled + take]);
        self.live()?;
        match result {
            Ok(0) => return Err(Failure::Interrupted),
            Ok(n) if n <= take => self.filled += n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(Turn::Yield);
            }
            _ => return Err(Failure::Interrupted),
        }
        if self.filled < limit {
            return Ok(Turn::Yield);
        }
        self.filled = 0;
        if let Some(e) = self.frame.take() {
            return self.complete(e);
        }
        let e = Envelope::parse(&self.header)?;
        self.reserve(e)?;
        if e.length == 0 {
            return self.complete(e);
        }
        self.frame = Some(e);
        Ok(Turn::Yield)
    }

    fn reserve(&mut self, e: Envelope) -> Result<(), Failure> {
        if HEADER + e.length > PLAINTEXT - self.charged {
            return Err(Failure::SizeLimit);
        }
        self.charged += HEADER + e.length;
        self.frames += 1;
        if self.body.is_none() {
            return self.wire.reserve(e);
        }
        match (e.kind, e.stream) {
            (0, 1) if e.flags & !9 == 0 && (e.flags & 8 == 0 || e.length > 0) => {
                self.connection.receive(e.length)?;
                self.stream.receive(e.length)
            }
            // This single-use profile answers only peer-initiated PING.
            (6, 0) if e.flags == 0 && e.length == 8 => self.control.schedule(HEADER + 8),
            _ => Err(FRAMING),
        }
    }

    fn complete(&mut self, e: Envelope) -> Result<Turn, Failure> {
        let bytes = &self.payload[..e.length];
        if self.body.is_none() {
            self.wire.consume(e, bytes)?;
            match self.wire.phase {
                Phase::AwaitAck => self.control.schedule(HEADER)?,
                Phase::Ready => self.wire.start_request()?,
                Phase::Complete => self.body = Some(self.wire.finish()?),
                _ => {}
            }
            return Ok(Turn::Yield);
        }
        if e.kind == 6 {
            return Ok(Turn::Yield);
        }
        let n = e.content(bytes).map_err(|_| FRAMING)?.len();
        let start = usize::from(e.flags & 8 != 0);
        // Pad length and padding consume flow credit, never body bytes.
        if n < e.length {
            self.release(e.length - n)?;
        }
        self.pending = Some(Pending {
            start,
            end: start + n,
            accepted: 0,
            last: e.flags & 1 != 0,
        });
        self.forward()
    }

    fn release(&mut self, n: usize) -> Result<(), Failure> {
        self.connection.release(n, &mut self.control)?;
        self.stream.release(n, &mut self.control)
    }

    fn forward(&mut self) -> Result<Turn, Failure> {
        let mut p = self.pending.take().ok_or(Failure::Interrupted)?;
        let mut data = Data {
            bytes: &self.payload[p.start..p.end],
            accepted: p.accepted,
        };
        let body = self.body.as_mut().ok_or(Failure::NotRunning)?;
        let Some(n) = data.forward(body)? else {
            p.accepted = data.accepted;
            self.pending = Some(p);
            return Ok(Turn::Blocked);
        };
        self.live()?;
        self.release(n)?;
        self.credit += n;
        if !p.last {
            return Ok(Turn::Yield);
        }
        self.control.schedule(GOAWAY)?;
        self.body
            .take()
            .ok_or(Failure::NotRunning)?
            .finish(End::Complete)?;
        Ok(Turn::Complete)
    }
}
