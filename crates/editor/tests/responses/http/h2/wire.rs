//! Single-use, offline receive profile for a fresh connection. Only the
//! host test fixture owns this parser. No socket, request encoder or retry.
use super::flow::HEADER;
use super::*;
use http::{H2Headers, H2Part, MAX_FIELD_BYTES, MAX_HEADER_BYTES};
#[path = "wire/cases.rs"]
mod cases;
const INVALID: Failure = Failure::Http(Rejection::Headers);

#[path = "wire/hpack.rs"]
mod hpack;
#[path = "wire/huffman.rs"]
mod huffman;
#[path = "wire/reader.rs"]
mod reader;
#[path = "wire/tables.rs"]
mod tables;

#[derive(Clone, Copy)]
struct Envelope {
    length: usize,
    kind: u8,
    flags: u8,
    stream: u32,
}

impl Envelope {
    fn parse(bytes: &[u8; HEADER]) -> Result<Self, Failure> {
        let [a, b, c, kind, flags, d, e, f, g] = *bytes;
        let length = u32::from_be_bytes([0, a, b, c]) as usize;
        if length > FRAME {
            return Err(Failure::SizeLimit);
        }
        Ok(Self {
            length,
            kind,
            flags,
            stream: u32::from_be_bytes([d, e, f, g]) & 0x7fff_ffff,
        })
    }

    fn content<'a>(&self, payload: &'a [u8]) -> Result<&'a [u8], Failure> {
        if payload.len() != self.length {
            return Err(INVALID);
        }
        if self.flags & 8 == 0 {
            return Ok(payload);
        }
        let (&pad, rest) = payload.split_first().ok_or(INVALID)?;
        let end = rest.len().checked_sub(usize::from(pad)).ok_or(INVALID)?;
        if rest[end..].iter().any(|&b| b != 0) {
            return Err(INVALID);
        }
        Ok(&rest[..end])
    }
}

enum Phase {
    PeerSettings,
    AwaitAck,
    Ready,
    Headers,
    Continuation,
    Complete,
}

struct Wire {
    head: Option<H2Headers>,
    phase: Phase,
    block: [u8; MAX_HEADER_BYTES],
    used: usize,
}

impl Wire {
    fn open(input: Response) -> Result<Self, Failure> {
        Ok(Self {
            head: Some(input.h2_headers(ENDPOINT, true, 0)?),
            phase: Phase::PeerSettings,
            block: [0; MAX_HEADER_BYTES],
            used: 0,
        })
    }

    // SETTINGS payload for this fixture. Advertise zero table, push and
    // peer streams, a 16 KiB stream window and a 16 KiB header list.
    fn offer(&self) -> &[u8] {
        &[
            0, 1, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 4, 0, 0, 64, 0, 0, 6, 0, 0,
            64, 0,
        ]
    }

    fn check(&self) -> Result<(), Failure> {
        self.head
            .as_ref()
            .ok_or(Failure::NotRunning)?
            .remaining_field_bytes()
            .map(drop)
    }

    fn reject(&mut self) {
        if let Some(head) = self.head.take() {
            head.reject();
        }
    }

    fn start_request(&mut self) -> Result<(), Failure> {
        self.check()?;
        if !matches!(self.phase, Phase::Ready) {
            self.reject();
            return Err(INVALID);
        }
        self.phase = Phase::Headers;
        Ok(())
    }

    // The complete-frame tests use the same two steps as the short reader.
    fn receive(&mut self, frame: &[u8]) -> Result<(), Failure> {
        let result = self.check().and_then(|_| {
            let (bytes, payload) = frame.split_first_chunk::<HEADER>().ok_or(INVALID)?;
            let envelope = Envelope::parse(bytes).map_err(|_| INVALID)?;
            self.reserve(envelope)?;
            self.consume(envelope, payload)
        });
        if result.is_err() {
            self.reject();
        }
        result
    }

    // Debit the whole declared payload, including padding, before a read.
    fn reserve(&mut self, envelope: Envelope) -> Result<(), Failure> {
        let Envelope {
            kind,
            stream,
            flags,
            length,
        } = envelope;
        match (&self.phase, kind, stream) {
            (Phase::PeerSettings, 4, 0)
                if flags == 0 && length <= 16 * 6 && length.is_multiple_of(6) =>
            {
                return Ok(());
            }
            (Phase::AwaitAck, 4, 0) if flags == 1 && length == 0 => return Ok(()),
            (Phase::Headers, 1, 1) if flags & !0x0c == 0 && (flags & 8 == 0 || length > 0) => {}
            (Phase::Continuation, 9, 1) if flags & !4 == 0 => {}
            _ => return Err(INVALID),
        }
        self.head
            .as_mut()
            .ok_or(Failure::NotRunning)?
            .push(H2Part::Fragment {
                payload_bytes: length,
                end_headers: flags & 4 != 0,
            })
    }

    fn consume(&mut self, envelope: Envelope, payload: &[u8]) -> Result<(), Failure> {
        self.check()?;
        let bytes = envelope.content(payload)?;
        match self.phase {
            Phase::PeerSettings => {
                settings(bytes)?;
                self.phase = Phase::AwaitAck;
            }
            Phase::AwaitAck => self.phase = Phase::Ready,
            Phase::Headers | Phase::Continuation => {
                let end = self.used + bytes.len();
                self.block
                    .get_mut(self.used..end)
                    .ok_or(INVALID)?
                    .copy_from_slice(bytes);
                self.used = end;
                self.phase = if envelope.flags & 4 != 0 {
                    Phase::Complete
                } else {
                    Phase::Continuation
                };
            }
            _ => return Err(INVALID),
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<Body, Failure> {
        let mut head = self.head.take().ok_or(Failure::NotRunning)?;
        head.remaining_field_bytes()?;
        let decoded = if matches!(self.phase, Phase::Complete) {
            hpack::decode(&self.block[..self.used], &mut head)
        } else {
            Err(INVALID)
        };
        if let Err(reason) = decoded {
            head.reject();
            return Err(reason);
        }
        head.finish()
    }
}

// Limit even the control traffic in this receive-only profile. No server
// push, no zero concurrency, and no stateful request encoder.
fn settings(payload: &[u8]) -> Result<(), Failure> {
    let (settings, tail) = payload.as_chunks::<6>();
    if settings.len() > 16 || !tail.is_empty() {
        return Err(INVALID);
    }
    for &[hi, lo, a, b, c, d] in settings {
        let id = u16::from_be_bytes([hi, lo]);
        let value = u32::from_be_bytes([a, b, c, d]);
        match id {
            2 if value != 0 => return Err(INVALID),
            3 if value == 0 => return Err(INVALID),
            4 if value > 0x7fff_ffff => return Err(INVALID),
            5 if !(16_384..=0xff_ffff).contains(&value) => return Err(INVALID),
            _ => {}
        }
    }
    Ok(())
}
