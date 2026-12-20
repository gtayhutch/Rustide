//! Offline host experiment. A script describes what a hypothetical bounded
//! decoder would observe. It neither parses HTTP/2 nor runs an h2 driver.
use super::*;
use std::sync::atomic::AtomicBool;

const PLAINTEXT: usize = 4 * 1024 * 1024;
const HEADER: usize = 9;
const PER_TURN: usize = 16;
const FRAMES: usize = 4096;
const CONTROL_OUTPUT: usize = 8192;
const UPDATE: usize = FRAME / 2;
const LIST: usize = http::MAX_HEADER_BYTES;
const FINAL: Frame<'static> = Frame::Headers(200, &[TYPE], 32);

#[derive(Clone, Copy)]
enum Frame<'a> {
    Headers(u16, &'a [(&'a str, &'a str)], usize),
    Data(&'a [u8], u8),
    Ping,
    WindowUpdate,
    // Ignored extension, still charged for its entire wire representation.
    Extension(usize),
    // Empty final DATA, with a decoder-confirmed clean end and no trailers.
    End,
}

impl Frame<'_> {
    fn wire_size(self) -> Result<usize, Failure> {
        let payload = match self {
            Self::Headers(_, _, encoded) | Self::Extension(encoded) => encoded,
            Self::Data(bytes, pad) => bytes
                .len()
                .checked_add(usize::from(pad) + usize::from(pad != 0))
                .ok_or(Failure::SizeLimit)?,
            Self::Ping => 8,
            Self::WindowUpdate => 4,
            Self::End => 0,
        };
        if payload > FRAME {
            return Err(Failure::SizeLimit);
        }
        Ok(HEADER + payload)
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Turn {
    Yield,
    Blocked,
    Complete,
}

struct Driver<'a> {
    stop: Arc<AtomicBool>,
    response: Option<Response>,
    body: Option<Body>,
    pending: Option<Data<'a>>,
    script: &'a [Frame<'a>],
    buffered: usize,
    partial: usize,
    received: usize,
    processed: usize,
    control: usize,
    releasable: usize,
    credit: usize,
}

fn start<'a>(script: &'a [Frame<'a>]) -> (ReplayState, Driver<'a>) {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let Replay {
        _host,
        base,
        stream,
        input,
        closed,
        elapsed,
    } = with_wake(Settings::STRICT, move || {
        signal.store(true, Ordering::Release)
    });
    (
        ReplayState {
            host: _host,
            base,
            stream,
            closed,
            elapsed,
        },
        Driver {
            stop,
            response: Some(input),
            body: None,
            pending: None,
            script,
            buffered: 0,
            partial: 0,
            received: 0,
            processed: 0,
            control: 0,
            releasable: 0,
            credit: 0,
        },
    )
}

struct ReplayState {
    host: CredentialHost,
    base: Snapshot,
    stream: Stream,
    closed: Arc<AtomicU64>,
    elapsed: Arc<AtomicU64>,
}

impl Driver<'_> {
    fn turn(&mut self, offered: usize) -> Result<Turn, Failure> {
        let result = self.advance(offered);
        if result.is_err() {
            // Dropping either sink interrupts delivery, even after a valid
            // model event. Never expose private decoder details to the editor.
            self.pending = None;
            self.response = None;
            self.body = None;
            self.buffered = 0;
            self.partial = 0;
            self.script = &[];
        }
        result
    }

    fn check(&self) -> Result<(), Failure> {
        if self.stop.load(Ordering::Acquire) {
            return Err(Failure::NotRunning);
        }
        Ok(())
    }

    fn charge_control(&mut self, n: usize) -> Result<(), Failure> {
        if n > CONTROL_OUTPUT - self.control {
            return Err(Failure::SizeLimit);
        }
        self.control += n;
        Ok(())
    }

    // Return credit to the decoder as soon as permitted. Model a separate
    // pair of WINDOW_UPDATE writes per half stream window, not per slice.
    fn release(&mut self, n: usize) -> Result<(), Failure> {
        let total = self.releasable + n;
        self.charge_control((total / UPDATE) * 2 * (HEADER + 4))?;
        self.releasable = total % UPDATE;
        Ok(())
    }

    fn forward(&mut self) -> Result<Turn, Failure> {
        let body = self.body.as_mut().ok_or(Failure::Interrupted)?;
        let Some(n) = self.pending.as_mut().unwrap().forward(body)? else {
            return Ok(Turn::Blocked);
        };
        self.pending = None;
        self.release(n)?;
        self.credit += n;
        Ok(Turn::Yield)
    }

    fn advance(&mut self, offered: usize) -> Result<Turn, Failure> {
        self.check()?;
        if self.pending.is_some() {
            return self.forward();
        }
        // Only one read per turn. Drain already buffered input before reading.
        if self.buffered == 0 {
            if self.received == PLAINTEXT && offered != 0 {
                return Err(Failure::SizeLimit);
            }
            self.buffered = offered.min(CHUNK_BYTES).min(PLAINTEXT - self.received);
            self.received += self.buffered;
        }
        for _ in 0..PER_TURN {
            self.check()?;
            if self.buffered == 0 {
                break;
            }
            if self.processed == FRAMES {
                return Err(Failure::SizeLimit);
            }
            let (&frame, rest) = self.script.split_first().ok_or(Failure::Interrupted)?;
            let size = frame.wire_size()?;
            let count = (size - self.partial).min(self.buffered);
            self.partial += count;
            self.buffered -= count;
            if self.partial != size {
                break;
            }
            self.partial = 0;
            self.processed += 1;
            self.script = rest;
            match frame {
                Frame::Ping => self.charge_control(HEADER + 8)?,
                Frame::WindowUpdate | Frame::Extension(_) => {}
                Frame::Headers(status, fields, _) => {
                    // A real decoder must enforce these while decoding.
                    if (100..200).contains(&status) || fields.len() > http::MAX_FIELDS {
                        return Err(Failure::Interrupted);
                    }
                    let response = self.response.take().ok_or(Failure::Interrupted)?;
                    let mut left = LIST - 1 - 42; // strict ceiling including :status
                    for (name, value) in fields {
                        for bytes in [32, name.len(), value.len()] {
                            left = left.checked_sub(bytes).ok_or(Failure::SizeLimit)?;
                        }
                    }
                    self.body = Some(response.begin(Head {
                        status,
                        ..head(fields)
                    })?);
                }
                Frame::Data(bytes, pad) => {
                    if pad != 0 {
                        self.release(usize::from(pad) + 1)?;
                    }
                    self.pending = Some(Data::new(bytes));
                    return self.forward();
                }
                Frame::End => {
                    self.body
                        .take()
                        .ok_or(Failure::Interrupted)?
                        .finish(End::Complete)?;
                    return Ok(Turn::Complete);
                }
            }
        }
        Ok(Turn::Yield)
    }
}

impl ReplayState {
    fn rejected(&mut self) {
        for _ in 0..32 {
            match self.stream.poll(&self.base) {
                Err(Failure::Interrupted) => {
                    assert!(self.stream.preview().is_none());
                    assert_eq!(self.closed.load(Ordering::Acquire), 1);
                    return;
                }
                Ok(DeliveryStep::Event(Event::Receiving | Event::Ignored)) => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        panic!("missing interruption");
    }
}

#[test]
fn buffered_controls_yield_without_another_read_and_stop_wins() {
    let script = [Frame::WindowUpdate; 256];
    for idle in [true, false] {
        let (mut state, mut driver) = start(&script);
        let wire = script.len() * (HEADER + 4);
        assert_eq!(driver.turn(wire), Ok(Turn::Yield));
        assert_eq!(driver.processed, PER_TURN);
        assert_eq!(driver.turn(CHUNK_BYTES), Ok(Turn::Yield));
        assert_eq!(driver.received, wire);
        assert_eq!(driver.processed, 2 * PER_TURN);
        if idle {
            state.elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
            assert_eq!(state.stream.tick(&state.base), Err(Failure::Interrupted));
        } else {
            state.host.sign_out();
            assert_eq!(
                state.stream.poll(&state.base),
                Err(Failure::PermissionRevoked)
            );
        }
        assert_eq!(driver.turn(1), Err(Failure::NotRunning));
        assert_eq!(driver.processed, 2 * PER_TURN);
        assert_eq!(driver.buffered, 0);
        assert!(state.stream.preview().is_none());
        assert_eq!(state.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn inbound_frame_count_and_control_writes_have_independent_budgets() {
    for (frame, limit) in [
        (Frame::WindowUpdate, FRAMES),
        (Frame::Ping, CONTROL_OUTPUT / (HEADER + 8)),
    ] {
        let frames = vec![frame; limit + 1];
        let (mut state, mut driver) = start(&frames);
        let mut remaining = limit * frame.wire_size().unwrap();
        for _ in 0..=limit {
            let before = driver.received;
            assert_eq!(driver.turn(remaining), Ok(Turn::Yield));
            remaining -= driver.received - before;
            if driver.processed == limit {
                break;
            }
        }
        assert_eq!(driver.processed, limit);
        assert_eq!(remaining, 0);
        let writes = driver.control;
        assert_eq!(
            driver.turn(frame.wire_size().unwrap()),
            Err(Failure::SizeLimit)
        );
        assert_eq!(driver.control, writes);
        state.rejected();
    }
}

#[test]
fn refuse_interim_and_excess_decoded_metadata_before_a_final_response() {
    let field = "a".repeat(http::MAX_FIELD_BYTES - 1);
    let full = ("x", field.as_str());
    let used = 42 + TYPE.0.len() + TYPE.1.len() + 5 * 32 + 3 * http::MAX_FIELD_BYTES;
    let tail = "a".repeat(LIST - used - 2);
    let mut fields = [TYPE, full, full, full, ("x", tail.as_str())];
    let valid = [Frame::Headers(200, &fields, 20)];
    let (_state, mut driver) = start(&valid);
    assert_eq!(driver.turn(HEADER + 20), Ok(Turn::Yield));
    assert!(driver.body.is_some());
    drop(driver);
    fields[4].0 = "xx";
    for (bad, reason) in [
        (Frame::Headers(103, &[], 1), Failure::Interrupted),
        (Frame::Headers(200, &fields, 20), Failure::SizeLimit),
        (Frame::Extension(usize::MAX), Failure::SizeLimit),
    ] {
        let frames = [bad, FINAL, Frame::End];
        let (mut state, mut driver) = start(&frames);
        assert_eq!(driver.turn(CHUNK_BYTES), Err(reason));
        assert!(driver.body.is_none());
        assert!(driver.processed <= 1);
        state.rejected();
    }
}

#[test]
fn exact_plaintext_limit_counts_padding_and_requires_the_last_end_byte() {
    let bytes = data();
    for extra in [0, 1] {
        let mut script = vec![Frame::Extension(FRAME - HEADER); PLAINTEXT / FRAME - 1];
        let tail = [FINAL, Frame::Data(&bytes, 255), Frame::End];
        let last = FRAME - HEADER - (HEADER + 32 + HEADER + bytes.len() + 256 + HEADER);
        script.push(Frame::Extension(last + extra));
        script.extend(tail);
        let (mut state, mut driver) = start(&script);
        for expected in 1..=PLAINTEXT / CHUNK_BYTES {
            assert_eq!(driver.turn(usize::MAX), Ok(Turn::Yield));
            assert_eq!(driver.received, expected * CHUNK_BYTES);
        }
        assert_eq!(driver.credit, bytes.len());
        assert_eq!(driver.releasable, bytes.len() + 256);
        assert_eq!(driver.control, 0);
        drain(&mut state.stream, &state.base);
        assert!(state.stream.preview().is_none());
        if extra == 0 {
            assert_eq!(driver.turn(0), Ok(Turn::Complete));
            assert!(matches!(
                state.stream.poll(&state.base),
                Ok(DeliveryStep::Event(Event::Reviewing(_)))
            ));
            assert_eq!(state.stream.preview().unwrap().after, "service_healthy");
        } else {
            assert_eq!(driver.turn(1), Ok(Turn::Yield));
            assert_eq!(driver.partial, HEADER - 1);
            assert_eq!(driver.turn(1), Err(Failure::SizeLimit));
            state.rejected();
        }
        assert_eq!(driver.received, PLAINTEXT);
        assert_eq!(driver.turn(1), Err(Failure::NotRunning));
        assert_eq!(state.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn queue_pressure_stops_reading_even_with_a_buffered_clean_end() {
    let bytes = full_frame();
    let frames = [FINAL, Frame::Data(&bytes, 0), Frame::End];
    let (mut state, mut driver) = start(&frames);
    for _ in 0..4 {
        assert_eq!(driver.turn(CHUNK_BYTES), Ok(Turn::Yield));
    }
    assert_eq!(driver.turn(3 * HEADER + 32), Ok(Turn::Blocked));
    let read = driver.received;
    assert_eq!(driver.turn(CHUNK_BYTES), Ok(Turn::Blocked));
    assert_eq!(
        (driver.buffered, driver.received, driver.credit),
        (HEADER, read, 0)
    );
    state.stream.cancel();
    assert_eq!(driver.turn(CHUNK_BYTES), Err(Failure::NotRunning));
    assert_eq!((driver.received, driver.credit), (read, 0));
    assert!(driver.pending.is_none());
    assert!(state.stream.preview().is_none());
    assert_eq!(state.closed.load(Ordering::Acquire), 1);
}

#[test]
fn fragmented_response_uses_batched_window_updates() {
    let bytes = data();
    assert!(bytes.len() * 2 * (HEADER + 4) > CONTROL_OUTPUT);
    let mut frames = vec![FINAL];
    frames.extend(bytes.chunks(1).map(|b| Frame::Data(b, 0)));
    frames.push(Frame::End);
    complete(&frames, bytes.len());
}

#[test]
fn full_body_budget_fits_without_unbounded_control_writes() {
    use rustide_editor::agent::responses::framing::MAX_STREAM_BYTES;
    let mut comment = vec![b':'; UPDATE];
    comment[UPDATE - 1] = b'\n';
    let last = full_frame();
    let mut script = vec![FINAL];
    script.extend(std::iter::repeat_n(
        Frame::Data(&comment, 0),
        (MAX_STREAM_BYTES - FRAME) / UPDATE,
    ));
    script.extend([Frame::Data(&last, 0), Frame::End]);
    complete(&script, MAX_STREAM_BYTES);
}

fn complete(script: &[Frame<'_>], payload: usize) {
    let (mut state, mut driver) = start(script);
    let total = script.iter().map(|f| f.wire_size().unwrap()).sum::<usize>();
    // A frame may straddle two reads. Allow for turns without a completed frame.
    for _ in 0..script.len() + total.div_ceil(CHUNK_BYTES) {
        if driver.turn(total - driver.received).unwrap() == Turn::Complete {
            break;
        }
        drain(&mut state.stream, &state.base);
    }
    assert_eq!(driver.processed, script.len());
    assert_eq!(driver.received, total);
    assert_eq!(driver.credit, payload);
    assert_eq!(driver.control, payload / UPDATE * 2 * (HEADER + 4));
    assert_eq!(driver.releasable, payload % UPDATE);
    assert!(matches!(
        state.stream.poll(&state.base),
        Ok(DeliveryStep::Event(Event::Reviewing(_)))
    ));
    assert_eq!(state.stream.preview().unwrap().after, "service_healthy");
    assert_eq!(state.closed.load(Ordering::Acquire), 1);
}
