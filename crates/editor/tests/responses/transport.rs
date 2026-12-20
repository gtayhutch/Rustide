use super::*;
use rustide_editor::agent::responses::{
    DeliveryStep,
    framing::MAX_STREAM_BYTES,
    transport::{CHUNK_BYTES, Ending, IDLE_LIMIT, QUEUE_CAPACITY, SimulatedBroker, Simulation},
};
use std::time::Instant;

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

fn prompt(
    base: &Snapshot,
    broker: SimulatedBroker,
    seconds: &Arc<AtomicU64>,
) -> Disclosure<SimulatedBroker> {
    let seconds = seconds.clone();
    Disclosure::with_clock(
        base,
        13..28,
        GOAL,
        &[],
        Limits::default(),
        broker,
        move || Duration::from_secs(seconds.load(Ordering::Acquire)),
    )
    .unwrap()
}

fn begin_replay(
    bytes: &[u8],
    size: usize,
    end: Ending,
) -> (Snapshot, Stream, Simulation, Arc<AtomicU64>) {
    let base = Document::new(TEXT).snapshot();
    let (broker, control) = Simulation::spawn(bytes, size, end).unwrap();
    let clock = Arc::new(AtomicU64::new(0));
    let prompt = prompt(&base, broker, &clock);
    let length = prompt.body().len();
    let stream = prompt.confirm(&base, 13..28).unwrap();
    assert_eq!(control.dispatched(), Some((stream.turn(), length)));
    (base, stream, control, clock)
}

#[test]
fn reject_invalid_limits_before_allocating_or_starting_delivery() {
    for size in [0, CHUNK_BYTES + 1, usize::MAX] {
        assert!(Simulation::spawn(&[], size, Ending::Clean).is_err());
    }
    assert!(Simulation::spawn(&vec![0; MAX_STREAM_BYTES + 1], 1, Ending::Clean).is_err());
    let (broker, control) =
        Simulation::spawn(&vec![0; MAX_STREAM_BYTES], CHUNK_BYTES, Ending::Clean).unwrap();
    drop(broker);
    wait_for(|| control.is_finished());
    assert_eq!(control.chunks_sent(), 0);
    control.join().unwrap();
}

#[test]
fn cancellation_and_dismissal_before_consent_never_dispatch() {
    let base = Document::new(TEXT).snapshot();
    for cancel in [false, true] {
        let (broker, control) = Simulation::spawn(b"data", 1, Ending::Stall).unwrap();
        let prompt = prompt(&base, broker, &Arc::new(AtomicU64::new(0)));
        assert_eq!(prompt.account(), "offline-simulation");
        assert!(control.dispatched().is_none());
        if cancel {
            assert!(control.cancel());
            assert!(matches!(
                prompt.confirm(&base, 13..28),
                Err(Error::Access(Access::Denied))
            ));
        } else {
            drop(prompt);
        }
        wait_for(|| control.is_finished());
        assert!(!control.cancel());
        assert!(control.dispatched().is_none());
        assert_eq!(control.chunks_sent(), 0);
        control.join().unwrap();
    }
}

#[test]
fn one_chunk_many_records_each_poll_is_bounded_and_eof_is_separate() {
    let records = envelopes::records();
    let data = envelopes::wire(&records);
    assert!(data.len() <= CHUNK_BYTES);
    let (base, mut stream, control, clock) =
        begin_replay(data.as_bytes(), CHUNK_BYTES, Ending::Clean);
    wait_for(|| control.is_finished());
    assert_eq!(control.chunks_sent(), 1);
    // The host was busy. Bytes ready to consume are not a stalled read.
    clock.store(IDLE_LIMIT.as_secs() + 1, Ordering::Release);
    assert_eq!(stream.tick(&base), Ok(State::Running));
    let turn = stream.turn();
    let mut fake = b"invalid".as_slice();
    assert!(stream.receive_bytes(&base, turn, Some(&mut fake)).is_err());
    assert_eq!(fake, b"invalid");
    assert!(stream.receive_bytes(&base, turn, None).is_err());
    assert!(stream.receive(&base, turn, 0, Packet::Failed).is_err());
    for _ in 0..records.len() {
        assert!(matches!(
            stream.poll(&base),
            Ok(DeliveryStep::Event(Event::Ignored | Event::Receiving))
        ));
        assert!(stream.preview().is_none());
    }
    assert_eq!(stream.meter().input_tokens, Some(50));
    // The LF after the final blank CR is still part of the same chunk.
    assert_eq!(
        stream.poll(&base),
        Ok(DeliveryStep::Event(Event::Receiving))
    );
    assert!(stream.preview().is_none());
    let Ok(DeliveryStep::Event(Event::Reviewing(_))) = stream.poll(&base) else {
        panic!()
    };
    assert!(!control.cancel());
    assert!(stream.poll(&base).is_err());
    assert_eq!(stream.preview().unwrap().after, "service_healthy");
    clock.store(Limits::default().elapsed.as_secs(), Ordering::Release);
    assert_eq!(stream.tick(&base), Ok(State::Paused(Pause::TimeLimit)));
    assert!(stream.preview().is_none());
    control.join().unwrap();
}

#[test]
fn cancel_wins_before_queued_eof_even_after_the_producer_exits() {
    let data = envelopes::wire(&envelopes::records()).replace("\r\n", "\n");
    let (base, mut stream, control, _) = begin_replay(data.as_bytes(), CHUNK_BYTES, Ending::Clean);
    wait_for(|| control.is_finished());
    for _ in 0..envelopes::records().len() {
        stream.poll(&base).unwrap();
    }
    assert_eq!(stream.meter().output_tokens, Some(12));
    assert!(control.cancel());
    assert!(!control.cancel());
    assert_eq!(stream.poll(&base), Ok(DeliveryStep::Cancelled));
    assert_eq!(stream.state(), State::Cancelled);
    assert!(stream.preview().is_none());
    assert!(stream.poll(&base).is_err());
    control.join().unwrap();
}

#[test]
fn stall_after_partial_data_resets_idle_time_only_on_progress() {
    let (base, mut stream, control, clock) = begin_replay(b"data: {", CHUNK_BYTES, Ending::Stall);
    wait_for(|| control.chunks_sent() == 1);
    let idle = IDLE_LIMIT.as_secs();
    clock.store(idle - 1, Ordering::Release);
    assert_eq!(
        stream.poll(&base),
        Ok(DeliveryStep::Event(Event::Receiving))
    );
    clock.store(2 * idle - 2, Ordering::Release);
    assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
    clock.store(2 * idle - 1, Ordering::Release);
    assert_eq!(stream.poll(&base), Err(Failure::Interrupted));
    assert_eq!(stream.state(), State::Failed(Failure::Interrupted));
    wait_for(|| control.is_finished());
    control.join().unwrap();
}

#[test]
fn time_limit_and_drop_release_a_producer_blocked_on_full_output() {
    for expire in [true, false] {
        let (base, mut stream, control, clock) = begin_replay(&[b'x'; 128], 1, Ending::Stall);
        wait_for(|| control.backpressured());
        if expire {
            clock.store(Limits::default().elapsed.as_secs(), Ordering::Release);
            assert_eq!(
                stream.poll(&base),
                Ok(DeliveryStep::Event(Event::Paused(Pause::TimeLimit)))
            );
        }
        drop(stream);
        wait_for(|| control.is_finished());
        assert_eq!(control.chunks_sent(), QUEUE_CAPACITY);
        control.join().unwrap();
    }
}

#[test]
fn malformed_input_releases_backpressure_without_a_second_request() {
    let (base, mut stream, control, _) =
        begin_replay(b"retry: 2\n\nunread suffix", 1, Ending::Clean);
    wait_for(|| control.backpressured());
    wait_for(|| match stream.poll(&base) {
        Ok(DeliveryStep::Waiting | DeliveryStep::Event(Event::Receiving)) => false,
        Err(Failure::UnexpectedFrame) => true,
        _ => panic!(),
    });
    wait_for(|| control.is_finished());
    assert_eq!(control.dispatched().unwrap().0, stream.turn());
    assert!(stream.preview().is_none());
    control.join().unwrap();
}

#[test]
fn revocation_wakes_an_unconfirmed_producer_and_prevents_authorization() {
    let base = Document::new(TEXT).snapshot();
    let (broker, producer) = Simulation::spawn(&[], 1, Ending::Stall).unwrap();
    let pending = prompt(&base, broker, &Arc::new(AtomicU64::new(0)));
    let stop = pending.revocation();
    assert!(stop.revoke());
    wait_for(|| producer.is_finished());
    assert!(producer.dispatched().is_none());
    assert!(matches!(
        pending.confirm(&base, 13..28),
        Err(Error::Agent(Failure::PermissionRevoked))
    ));
    producer.join().unwrap();
    let host = Host::default();
    let pending = prepare(&base, &host);
    assert!(pending.revocation().revoke());
    assert!(pending.confirm(&base, 13..28).is_err());
    assert_eq!(host.log.lock().unwrap().credentials, 0);
}

#[test]
fn revoked_after_clean_eof_and_join_cannot_commit_a_saved_proposal_id() {
    let mut doc = Document::new(TEXT);
    let base = doc.snapshot();
    let bytes = envelopes::wire(&envelopes::records()).replace("\r\n", "\n");
    let (broker, producer) =
        Simulation::spawn(bytes.as_bytes(), CHUNK_BYTES, Ending::Clean).unwrap();
    let pending = prompt(&base, broker, &Arc::new(AtomicU64::new(0)));
    let signal = pending.revocation();
    let mut stream = pending.confirm(&base, 13..28).unwrap();
    wait_for(|| producer.is_finished());
    for _ in 0..envelopes::records().len() {
        stream.poll(&base).unwrap();
    }
    let DeliveryStep::Event(Event::Reviewing(id)) = stream.poll(&base).unwrap() else {
        panic!()
    };
    producer.join().unwrap();
    assert!(stream.preview().is_some());
    assert!(signal.revoke());
    assert!(stream.preview().is_none());
    assert_eq!(stream.accept(&mut doc, id), Err(Failure::PermissionRevoked));
    assert_eq!(stream.state(), State::Failed(Failure::PermissionRevoked));
    assert_eq!(doc.undo_depth(), 0);
    assert_eq!(doc.text(), TEXT);
}

#[test]
fn cancellation_during_usage_wins_even_if_the_inner_clock_expires_or_regresses() {
    let base = Document::new(TEXT).snapshot();
    let records = envelopes::records();
    let bytes = envelopes::wire(&records).replace("\r\n", "\n");
    for elapsed in [
        Duration::ZERO,
        Limits::default().elapsed + Duration::from_secs(1),
    ] {
        let (broker, producer) =
            Simulation::spawn(bytes.as_bytes(), CHUNK_BYTES, Ending::Clean).unwrap();
        let control = Arc::new(producer);
        let stop = control.clone();
        let samples = Arc::new(AtomicU64::new(2));
        let clock = samples.clone();
        let prompt = Disclosure::with_clock(
            &base,
            13..28,
            GOAL,
            &[],
            Limits::default(),
            broker,
            move || {
                // First sample is the poll timer, second is the usage frame.
                if clock.fetch_add(1, Ordering::Relaxed) == 1 {
                    assert!(stop.cancel());
                    return elapsed;
                }
                Duration::from_secs(1)
            },
        );
        let mut stream = prompt.unwrap().confirm(&base, 13..28).unwrap();
        wait_for(|| control.is_finished());
        for _ in 1..records.len() {
            stream.poll(&base).unwrap();
        }
        samples.store(0, Ordering::Relaxed);
        assert_eq!(stream.poll(&base), Ok(DeliveryStep::Cancelled));
        assert_eq!(stream.state(), State::Cancelled);
        assert!(stream.preview().is_none());
        drop(stream);
        Arc::into_inner(control).unwrap().join().unwrap();
    }
}
