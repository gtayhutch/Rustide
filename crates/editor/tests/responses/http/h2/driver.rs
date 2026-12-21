//! Offline host experiment. A script describes what a hypothetical bounded
//! decoder would observe. It neither parses HTTP/2 nor runs an h2 driver.
use super::*;
use std::sync::atomic::AtomicBool;

const PLAINTEXT: usize = 4 * 1024 * 1024;
const HEADER: usize = 9;
const PER_TURN: usize = 16;
const FRAMES: usize = 4096;
const CONTROL_OUTPUT: usize = 8192;
const CONNECTION: usize = 65_535;
const WINDOW_UPDATE: usize = HEADER + 4;
const GOAWAY: usize = HEADER + 8;
// Begin after settings synchronization. Charge five client settings (table,
// push, peer streams, stream window, list) plus the ACK of peer settings.
const SETUP: usize = HEADER + 5 * 6 + HEADER;
const LIST: usize = http::MAX_HEADER_BYTES;
const FINAL: Frame<'static> = Frame::Headers(200, &[TYPE], 32);

#[derive(Clone, Copy)]
enum Frame<'a> {
    Headers(u16, &'a [(&'a str, &'a str)], usize),
    Data(&'a [u8], Option<u8>),
    Settings,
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
                .checked_add(pad.map_or(0, |n| usize::from(n) + 1))
                .ok_or(Failure::SizeLimit)?,
            Self::Ping => 8,
            Self::WindowUpdate => 4,
            Self::Settings | Self::End => 0,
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

// One cumulative budget, including work scheduled but not yet flushed.
#[derive(Default)]
struct Control {
    scheduled: usize,
}

impl Control {
    fn schedule(&mut self, bytes: usize) -> Result<(), Failure> {
        if bytes > CONTROL_OUTPUT - self.scheduled {
            return Err(Failure::SizeLimit);
        }
        self.scheduled += bytes;
        Ok(())
    }
}

struct Window<const LIMIT: usize> {
    remaining: usize,
    unclaimed: usize,
}

impl<const LIMIT: usize> Window<LIMIT> {
    fn new() -> Self {
        Self {
            remaining: LIMIT,
            unclaimed: 0,
        }
    }

    fn receive(&mut self, n: usize) -> Result<(), Failure> {
        self.remaining = self.remaining.checked_sub(n).ok_or(Failure::SizeLimit)?;
        Ok(())
    }

    fn release(&mut self, n: usize, control: &mut Control) -> Result<(), Failure> {
        if n > LIMIT - self.remaining - self.unclaimed {
            return Err(Failure::Interrupted);
        }
        self.unclaimed += n;
        // h2 0.4.21 FlowControl::unclaimed_capacity, with fixed targets.
        // Model an immediate writer turn after each release. Only a scheduled
        // update can restore the peer's allowance for the next DATA frame.
        if self.unclaimed > 0 && self.unclaimed >= self.remaining / 2 {
            control.schedule(WINDOW_UPDATE)?;
            self.remaining += self.unclaimed;
            self.unclaimed = 0;
        }
        Ok(())
    }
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
    control: Control,
    connection: Window<CONNECTION>,
    stream: Window<FRAME>,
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
    let mut control = Control::default();
    control.schedule(SETUP).unwrap();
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
            control,
            connection: Window::new(),
            stream: Window::new(),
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
        if self.stop.load(Ordering::Acquire) || (self.response.is_none() && self.body.is_none()) {
            return Err(Failure::NotRunning);
        }
        Ok(())
    }

    fn release(&mut self, n: usize) -> Result<(), Failure> {
        self.check()?;
        self.connection.release(n, &mut self.control)?;
        self.stream.release(n, &mut self.control)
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
                Frame::Ping => self.control.schedule(HEADER + 8)?,
                Frame::Settings => self.control.schedule(HEADER)?,
                Frame::WindowUpdate | Frame::Extension(_) => {}
                Frame::Headers(status, fields, encoded) => {
                    use http::H2Part::*;
                    if (100..200).contains(&status) || fields.len() > http::MAX_FIELDS {
                        self.control.schedule(HEADER + 4)?; // RST_STREAM
                    }
                    let response = self.response.take().ok_or(Failure::Interrupted)?;
                    let mut section = response.h2_headers(ENDPOINT, true, 0)?;
                    section.push(Fragment {
                        payload_bytes: encoded,
                        end_headers: true,
                    })?;
                    section.push(Status(status))?;
                    for (name, value) in fields {
                        section.push(Name(name.as_bytes()))?;
                        if !value.is_empty() {
                            section.push(Value(value.as_bytes()))?;
                        }
                        section.push(EndField)?;
                    }
                    self.body = Some(section.finish()?);
                }
                Frame::Data(bytes, _) => {
                    if self.body.is_none() {
                        return Err(Failure::Interrupted);
                    }
                    let flow = size - HEADER;
                    self.connection.receive(flow)?;
                    self.stream.receive(flow)?;
                    if flow > bytes.len() {
                        self.release(flow - bytes.len())?;
                    }
                    self.pending = Some(Data::new(bytes));
                    return self.forward();
                }
                Frame::End => {
                    let body = self.body.take().ok_or(Failure::Interrupted)?;
                    // A single-use exchange must afford its orderly shutdown
                    // before any proposal can be released.
                    self.control.schedule(GOAWAY)?;
                    body.finish(End::Complete)?;
                    return Ok(Turn::Complete);
                }
            }
        }
        Ok(Turn::Yield)
    }
}

impl ReplayState {
    fn rejected(&mut self) {
        self.failed(Failure::Interrupted)
    }

    fn failed(&mut self, reason: Failure) {
        for _ in 0..32 {
            match self.stream.poll(&self.base) {
                Err(error) if error == reason => {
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
        (Frame::Ping, (CONTROL_OUTPUT - SETUP) / (HEADER + 8)),
        (Frame::Settings, (CONTROL_OUTPUT - SETUP) / HEADER),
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
        let writes = driver.control.scheduled;
        assert_eq!(
            driver.turn(frame.wire_size().unwrap()),
            Err(Failure::SizeLimit)
        );
        assert_eq!(driver.control.scheduled, writes);
        assert_eq!(driver.turn(1), Err(Failure::NotRunning));
        state.rejected();
    }
}

#[test]
fn stream_and_connection_update_at_distinct_remaining_window_thresholds() {
    let (_state, mut driver) = start(&[]);
    // Exactly 5,461 bytes qualify against 10,923 remaining. Four such
    // batches leave the connection one byte short of its own threshold.
    for (n, updates, stream, connection) in [
        (5460, 0, 5460, 5460),
        (1, 1, 0, 5461),
        (5461, 2, 0, 10922),
        (5461, 3, 0, 16383),
        (5461, 4, 0, 21844),
        (1, 5, 1, 0),
    ] {
        driver.connection.receive(n).unwrap();
        driver.stream.receive(n).unwrap();
        driver.release(n).unwrap();
        assert_eq!(driver.control.scheduled, SETUP + updates * WINDOW_UPDATE);
        assert_eq!(driver.stream.unclaimed, stream);
        assert_eq!(driver.stream.remaining, FRAME - stream);
        assert_eq!(driver.connection.unclaimed, connection);
        assert_eq!(driver.connection.remaining, CONNECTION - connection);
    }
    // No outstanding payload. Even a single duplicate byte is refused.
    assert_eq!(driver.release(1), Err(Failure::Interrupted));
    assert_eq!(driver.control.scheduled, SETUP + 5 * WINDOW_UPDATE);
}

#[test]
fn padding_cannot_take_a_frame_over_the_advertised_window() {
    let bytes = full_frame();
    // A zero-valued pad length still consumes one byte. The first frame
    // leaves one byte unclaimed, so the next frame is one byte too large.
    let frames = [
        FINAL,
        Frame::Data(&[], Some(0)),
        Frame::Data(&bytes, None),
        Frame::End,
    ];
    let (mut state, mut driver) = start(&frames);
    assert_eq!(driver.turn(HEADER + 32 + HEADER + 1), Ok(Turn::Yield));
    for _ in 0..4 {
        assert_eq!(driver.turn(CHUNK_BYTES), Ok(Turn::Yield));
    }
    assert_eq!(driver.stream.remaining, FRAME - 1);
    assert_eq!(driver.turn(2 * HEADER), Err(Failure::SizeLimit));
    assert_eq!((driver.credit, driver.control.scheduled), (0, SETUP));
    state.rejected();
}

#[test]
fn a_connection_update_cannot_also_pay_for_a_stream_update() {
    let mut comment = vec![b':'; FRAME / 2];
    comment[FRAME / 2 - 1] = b'\n';
    // Leave room for just three updates. On the third DATA frame both
    // windows are due, but only the connection write can be scheduled.
    let mut script = vec![Frame::Ping; 472];
    script.extend([Frame::Settings; 9]);
    script.push(FINAL);
    script.extend([Frame::Data(&comment, None); 3]);
    script.push(Frame::End);
    let (mut state, mut driver) = start(&script);
    let total = script.iter().map(|f| f.wire_size().unwrap()).sum::<usize>();
    for _ in 0..script.len() {
        match driver.turn(total - driver.received) {
            Err(Failure::SizeLimit) => break,
            Ok(Turn::Yield) => drain(&mut state.stream, &state.base),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(driver.control.scheduled, CONTROL_OUTPUT);
    assert_eq!(driver.connection.remaining, CONNECTION);
    assert_eq!(driver.stream.remaining, FRAME / 2);
    assert_eq!(driver.stream.unclaimed, FRAME / 2);
    assert_eq!(driver.processed, script.len() - 1);
    assert_eq!(driver.turn(0), Err(Failure::NotRunning));
    state.rejected();
}

#[test]
fn shutdown_must_fit_even_after_a_valid_model_event() {
    let bytes = data();
    // Swapping one PING for two empty SETTINGS increases ACK costs by one.
    for (pings, settings, extra) in [(477, 2, 0), (476, 4, 1)] {
        let mut script = vec![Frame::Ping; pings];
        script.extend(std::iter::repeat_n(Frame::Settings, settings));
        script.extend([FINAL, Frame::Data(&bytes, None), Frame::End]);
        let (mut state, mut driver) = start(&script);
        let total = script.iter().map(|f| f.wire_size().unwrap()).sum::<usize>();
        for _ in 0..script.len() {
            assert_eq!(driver.turn(total - driver.received), Ok(Turn::Yield));
            if driver.credit == bytes.len() {
                break;
            }
        }
        drain(&mut state.stream, &state.base);
        assert_eq!(state.stream.meter().output_tokens, Some(12));
        assert!(state.stream.preview().is_none());
        let scheduled = CONTROL_OUTPUT - GOAWAY + extra;
        assert_eq!(driver.control.scheduled, scheduled);
        if extra == 0 {
            assert_eq!(driver.turn(0), Ok(Turn::Complete));
            assert_eq!(driver.control.scheduled, CONTROL_OUTPUT);
            assert!(matches!(
                state.stream.poll(&state.base),
                Ok(DeliveryStep::Event(Event::Reviewing(_)))
            ));
        } else {
            assert_eq!(driver.turn(0), Err(Failure::SizeLimit));
            assert_eq!(driver.control.scheduled, scheduled);
            assert_eq!(driver.turn(CHUNK_BYTES), Err(Failure::NotRunning));
            state.rejected();
        }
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
    for (bad, reason, reset) in [
        (
            Frame::Headers(103, &[], 1),
            Failure::Http(Rejection::Status),
            HEADER + 4,
        ),
        (
            Frame::Headers(200, &fields, 20),
            Failure::Http(Rejection::Headers),
            0,
        ),
        (Frame::Extension(usize::MAX), Failure::SizeLimit, 0),
        (Frame::Data(&[], Some(0)), Failure::Interrupted, 0),
        (Frame::End, Failure::Interrupted, 0),
    ] {
        let frames = [bad, FINAL, Frame::End];
        let (mut state, mut driver) = start(&frames);
        assert_eq!(driver.turn(CHUNK_BYTES), Err(reason));
        assert_eq!(driver.control.scheduled, SETUP + reset);
        assert!(driver.body.is_none());
        assert!(driver.processed <= 1);
        if matches!(reason, Failure::Http(_)) {
            state.failed(reason);
        } else {
            state.rejected();
        }
    }
}

#[test]
fn exact_plaintext_limit_counts_padding_and_requires_the_last_end_byte() {
    let bytes = data();
    for extra in [0, 1] {
        let mut script = vec![Frame::Extension(FRAME - HEADER); PLAINTEXT / FRAME - 1];
        let tail = [FINAL, Frame::Data(&bytes, Some(255)), Frame::End];
        let last = FRAME - HEADER - (HEADER + 32 + HEADER + bytes.len() + 256 + HEADER);
        script.push(Frame::Extension(last + extra));
        script.extend(tail);
        let (mut state, mut driver) = start(&script);
        for expected in 1..=PLAINTEXT / CHUNK_BYTES {
            assert_eq!(driver.turn(usize::MAX), Ok(Turn::Yield));
            assert_eq!(driver.received, expected * CHUNK_BYTES);
        }
        assert_eq!(driver.credit, bytes.len());
        assert_eq!(driver.stream.unclaimed, bytes.len() + 256);
        assert_eq!(driver.connection.unclaimed, bytes.len() + 256);
        assert_eq!(driver.control.scheduled, SETUP);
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
    let mut bytes = full_frame();
    for (pad, overhead, updates) in [(None, 0, 0), (Some(0), 1, 1), (Some(255), 256, 1)] {
        bytes[overhead] = b':'; // Preserve the SSE comment after trimming.
        let frames = [FINAL, Frame::Data(&bytes[overhead..], pad), Frame::End];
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
        // At a zero remaining window even a single padding byte may be returned,
        // but no retained payload may be released on cancellation.
        assert_eq!(driver.stream.remaining, overhead);
        assert_eq!(driver.connection.remaining, CONNECTION - FRAME);
        assert_eq!(driver.connection.unclaimed, overhead);
        assert_eq!(driver.control.scheduled, SETUP + updates * WINDOW_UPDATE);
        assert!(driver.pending.is_none());
        assert!(state.stream.preview().is_none());
        assert_eq!(state.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn fragmented_response_uses_batched_window_updates() {
    let bytes = data();
    assert!(bytes.len() * 2 * (HEADER + 4) > CONTROL_OUTPUT);
    let mut frames = vec![FINAL];
    frames.extend(bytes.chunks(1).map(|b| Frame::Data(b, None)));
    frames.push(Frame::End);
    complete(&frames, bytes.len(), 0);
}

#[test]
fn full_body_budget_fits_without_unbounded_control_writes() {
    use rustide_editor::agent::responses::framing::MAX_STREAM_BYTES;
    let mut comment = vec![b':'; FRAME / 2];
    comment[FRAME / 2 - 1] = b'\n';
    let last = full_frame();
    let mut script = vec![FINAL];
    script.extend(std::iter::repeat_n(
        Frame::Data(&comment, None),
        (MAX_STREAM_BYTES - FRAME) / comment.len(),
    ));
    script.extend([Frame::Data(&last, None), Frame::End]);
    // Each 8 KiB comment triggers a stream update, every third a connection
    // update. The final 16 KiB completes both windows' next batches.
    complete(&script, MAX_STREAM_BYTES, 255 + 85);
}

fn complete(script: &[Frame<'_>], payload: usize, updates: usize) {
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
    assert_eq!(
        driver.control.scheduled,
        SETUP + updates * WINDOW_UPDATE + GOAWAY
    );
    assert!(matches!(
        state.stream.poll(&state.base),
        Ok(DeliveryStep::Event(Event::Reviewing(_)))
    ));
    assert_eq!(state.stream.preview().unwrap().after, "service_healthy");
    assert_eq!(state.closed.load(Ordering::Acquire), 1);
}
