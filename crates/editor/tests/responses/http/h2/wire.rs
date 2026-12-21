//! Single-use, offline receive profile for a fresh connection. Only the
//! host test fixture owns this parser. No socket, request encoder or retry.
use super::*;
use http::{H2Headers, H2Part, MAX_FIELD_BYTES, MAX_HEADER_BYTES};
#[path = "wire/cases.rs"]
mod cases;
const INVALID: Failure = Failure::Http(Rejection::Headers);

#[path = "wire/hpack.rs"]
mod hpack;
#[path = "wire/huffman.rs"]
mod huffman;
#[path = "wire/tables.rs"]
mod tables;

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

    // Client SETTINGS payload. The fixture simulates sending this at open
    // and acknowledging the peer settings before admitting the request.
    fn offer(&self) -> &[u8] {
        &[0, 1, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0]
    }

    fn start_request(&mut self) -> Result<(), Failure> {
        self.advance(None)
    }

    // One complete borrowed frame. A live reader would have to validate
    // the fixed nine-byte header before reading a payload into its buffer.
    fn receive(&mut self, frame: &[u8]) -> Result<(), Failure> {
        self.advance(Some(frame))
    }

    fn advance(&mut self, frame: Option<&[u8]>) -> Result<(), Failure> {
        let mut head = self.head.take().ok_or(Failure::NotRunning)?;
        let result = head.remaining_field_bytes().and_then(|_| match frame {
            Some(frame) => self.accept(frame, &mut head),
            None if matches!(self.phase, Phase::Ready) => {
                self.phase = Phase::Headers;
                Ok(())
            }
            None => Err(INVALID),
        });
        if result.is_ok() {
            self.head = Some(head);
        } else {
            head.reject();
        }
        result
    }

    fn accept(&mut self, frame: &[u8], head: &mut H2Headers) -> Result<(), Failure> {
        let (header, payload) = frame.split_at_checked(9).ok_or(INVALID)?;
        let length = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
        let stream = u32::from_be_bytes(header[5..].try_into().map_err(|_| INVALID)?) & 0x7fff_ffff;
        if length > FRAME || length != payload.len() {
            return Err(INVALID);
        }
        let flags = header[4];
        match (&self.phase, header[3], stream) {
            (Phase::PeerSettings, 4, 0) if flags == 0 => {
                settings(payload)?;
                self.phase = Phase::AwaitAck;
                return Ok(());
            }
            (Phase::AwaitAck, 4, 0) if flags == 1 && length == 0 => {
                self.phase = Phase::Ready;
                return Ok(());
            }
            // Require an open response body. No priority signalling.
            (Phase::Headers, 1, 1) if flags & !0x0c == 0 => {}
            (Phase::Continuation, 9, 1) if flags & !4 == 0 => {}
            _ => return Err(INVALID),
        }
        let end_headers = flags & 4 != 0;
        head.push(H2Part::Fragment {
            payload_bytes: length,
            end_headers,
        })?;
        let bytes = if flags & 8 != 0 {
            let (&pad, rest) = payload.split_first().ok_or(INVALID)?;
            let end = rest.len().checked_sub(usize::from(pad)).ok_or(INVALID)?;
            if rest[end..].iter().any(|&b| b != 0) {
                return Err(INVALID);
            }
            &rest[..end]
        } else {
            payload
        };
        let end = self.used + bytes.len();
        self.block
            .get_mut(self.used..end)
            .ok_or(INVALID)?
            .copy_from_slice(bytes);
        self.used = end;
        self.phase = if end_headers {
            Phase::Complete
        } else {
            Phase::Continuation
        };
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
