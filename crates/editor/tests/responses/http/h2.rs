//! Exercise the host contract using scripts and isolated header wire tests.
//! No socket, credentials or transport dependency.
#[path = "h2/driver.rs"]
mod driver;
#[path = "h2/flow.rs"]
mod flow;
#[path = "h2/headers.rs"]
mod headers;
#[path = "h2/isolation.rs"]
mod isolation;
#[path = "h2/wire.rs"]
mod wire;

use super::*;
use http::{Body, End, Flow};
use rustide_editor::agent::responses::transport::{CHUNK_BYTES, IDLE_LIMIT, QUEUE_CAPACITY};

const FRAME: usize = 16 * 1024;

// Hold a single borrowed frame across pressure. Advance the cursor on
// acceptance, but release capacity only after the last retained slice drains.
struct Data<'a> {
    bytes: &'a [u8],
    accepted: usize,
}

impl<'a> Data<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        assert!(bytes.len() <= FRAME);
        Self { bytes, accepted: 0 }
    }

    // Only Some(n) permits the host to return n bytes of receive credit.
    fn forward(&mut self, body: &mut Body) -> Result<Option<usize>, Failure> {
        if body.flush()? == Flow::Backpressured {
            return Ok(None);
        }
        for chunk in self.bytes[self.accepted..].chunks(CHUNK_BYTES) {
            let flow = body.write(chunk)?;
            self.accepted += chunk.len();
            if flow == Flow::Backpressured {
                return Ok(None);
            }
        }
        let credit = self.accepted;
        *self = Self::new(&[]);
        Ok(Some(credit))
    }
}

fn full_frame() -> Vec<u8> {
    let events = data();
    let mut bytes = vec![b':'; FRAME - events.len() - 1];
    bytes.push(b'\n');
    bytes.extend(events);
    bytes
}

#[test]
fn withhold_capacity_across_every_split_and_require_a_separate_end() {
    let bytes = full_frame();
    for occupied in 1..=QUEUE_CAPACITY {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut body = input.begin(head(&[TYPE])).unwrap();
        for _ in 1..occupied {
            assert_eq!(body.write(b":\n"), Ok(Flow::Ready));
        }
        let mut frame = Data::new(&bytes);
        for full in (1..=occupied).rev() {
            assert_eq!(frame.forward(&mut body), Ok(None));
            assert_eq!(frame.accepted, (QUEUE_CAPACITY + 1 - full) * CHUNK_BYTES);
            assert_eq!(frame.forward(&mut body), Ok(None));
            assert!(matches!(
                stream.poll(&base),
                Ok(DeliveryStep::Event(Event::Receiving))
            ));
        }
        assert_eq!(frame.forward(&mut body), Ok(Some(FRAME)));
        assert_eq!(frame.forward(&mut body), Ok(Some(0)));
        drain(&mut stream, &base);
        assert_eq!(stream.meter().output_tokens, Some(12));
        let mut empty = Data::new(&[]);
        assert_eq!(empty.forward(&mut body), Ok(Some(0)));
        assert_eq!(empty.accepted, 0);
        assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
        assert!(stream.preview().is_none());
        body.finish(End::Complete).unwrap();
        assert!(matches!(
            stream.poll(&base),
            Ok(DeliveryStep::Event(Event::Reviewing(_)))
        ));
        assert_eq!(stream.preview().unwrap().after, "service_healthy");
        assert_eq!(closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn stop_or_deadline_preempts_a_partly_forwarded_frame() {
    let bytes = full_frame();
    for reason in 0..3 {
        let Replay {
            mut _host,
            base,
            mut stream,
            input,
            closed,
            elapsed,
        } = replay();
        let mut body = input.begin(head(&[TYPE])).unwrap();
        for _ in 1..QUEUE_CAPACITY {
            assert_eq!(body.write(b":\n"), Ok(Flow::Ready));
        }
        let mut frame = Data::new(&bytes);
        assert_eq!(frame.forward(&mut body), Ok(None));
        assert_eq!(frame.accepted, CHUNK_BYTES);
        match reason {
            0 => stream.cancel(),
            1 => {
                _host.sign_out();
                assert_eq!(closed.load(Ordering::Acquire), 1);
                assert_eq!(stream.poll(&base), Err(Failure::PermissionRevoked));
            }
            _ => {
                elapsed.store(Limits::default().elapsed.as_secs(), Ordering::Release);
                assert_eq!(stream.tick(&base), Ok(State::Paused(Pause::TimeLimit)));
            }
        }
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert_eq!(frame.forward(&mut body), Err(Failure::NotRunning));
        assert_eq!(frame.accepted, CHUNK_BYTES);
        assert_eq!(body.finish(End::Complete), Err(Failure::NotRunning));
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert!(stream.preview().is_none());
    }
}

#[test]
fn empty_payloads_do_not_extend_idle_time_or_confirm_completion() {
    for complete in [false, true] {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            elapsed,
        } = replay();
        let mut body = input.begin(head(&[TYPE])).unwrap();
        if complete {
            assert_eq!(body.write(&data()), Ok(Flow::Ready));
        }
        drain(&mut stream, &base);
        for seconds in 1..IDLE_LIMIT.as_secs() {
            elapsed.store(seconds, Ordering::Release);
            assert_eq!(Data::new(&[]).forward(&mut body), Ok(Some(0)));
            assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
        }
        elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
        assert_eq!(stream.tick(&base), Err(Failure::Interrupted));
        assert!(stream.preview().is_none());
        assert_eq!(body.finish(End::Complete), Err(Failure::NotRunning));
        assert_eq!(closed.load(Ordering::Acquire), 1);
    }
}

// A host may still be arranging a connection after the local dispatch.
// Use a latched stop and a separate exit acknowledgment. No real DNS or TLS.
#[test]
fn stopping_before_or_during_setup_wakes_a_cooperative_host() {
    for early in [true, false] {
        let (wake, stop) = sync_channel(1);
        let Replay {
            mut _host,
            base,
            mut stream,
            input,
            closed,
            elapsed,
        } = with_wake(Settings::STRICT, move || wake.try_send(()).unwrap());
        let timeout = Duration::from_secs(10);
        if early {
            _host.sign_out();
            assert_eq!(closed.load(Ordering::Acquire), 1);
        }
        let (installed, ready) = sync_channel(1);
        let (exit, exited) = sync_channel(1);
        let worker = std::thread::spawn(move || {
            if early {
                stop.try_recv().unwrap();
            } else {
                installed.try_send(()).unwrap();
                stop.recv_timeout(timeout).unwrap();
            }
            // A stale readiness notification cannot reopen the exchange.
            assert_eq!(input.begin(head(&[TYPE])).err(), Some(Failure::NotRunning));
            exit.try_send(()).unwrap();
        });
        if early {
            assert_eq!(stream.poll(&base), Err(Failure::PermissionRevoked));
        } else {
            ready.recv_timeout(timeout).unwrap();
            assert!(exited.try_recv().is_err());
            elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
            assert_eq!(stream.tick(&base), Err(Failure::Interrupted));
        }
        exited.recv_timeout(timeout).unwrap();
        worker.join().unwrap();
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert!(stream.preview().is_none());
    }
}
