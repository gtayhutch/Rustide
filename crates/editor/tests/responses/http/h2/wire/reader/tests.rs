use super::super::cases::{VALID, frame};
use super::*;
use std::io::{self, Read};

fn setup() -> Vec<u8> {
    [
        frame(4, 0, 0, &[]),
        frame(4, 1, 0, &[]),
        frame(1, 4, 1, VALID),
    ]
    .concat()
}

#[test]
fn an_oversize_declaration_never_requests_a_payload_byte() {
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    let mut bytes = frame(4, 0, 0, &[0; 12]);
    bytes[..3].copy_from_slice(&[0, 64, 1]);
    let mut source = bytes.as_slice();
    assert_eq!(reader.turn(&mut source), Err(Failure::SizeLimit));
    assert_eq!(source.len(), 12);
    assert_eq!(reader.turn(&mut source), Err(Failure::NotRunning));
    assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
    assert_eq!(r.closed.load(Ordering::Acquire), 1);
}

#[test]
fn final_data_waits_for_capacity_before_ending_the_exchange() {
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    let bytes = [
        setup(),
        frame(0, 1, 1, &full_frame()),
        frame(0, 1, 1, b"late"),
    ]
    .concat();
    let mut source = bytes.as_slice();
    for _ in 0..8 {
        assert_eq!(reader.turn(&mut source), Ok(Turn::Yield));
    }
    assert_eq!(reader.turn(&mut source), Ok(Turn::Blocked));
    for _ in 0..16 {
        assert_eq!(reader.turn(&mut source), Ok(Turn::Blocked));
        assert_eq!(reader.credit, 0);
        assert_eq!(source.len(), 13);
        assert_eq!(reader.stream.remaining, 0);
    }
    drain(&mut r.stream, &r.base);
    assert!(r.stream.preview().is_none());
    assert_eq!(reader.turn(&mut source), Ok(Turn::Complete));
    assert_eq!(reader.credit, FRAME);
    assert_eq!(reader.turn(&mut source), Err(Failure::NotRunning));
    assert_eq!(source.len(), 13);
    review(&mut r.stream, &r.base);
    assert_eq!(r.closed.load(Ordering::Acquire), 1);
}
fn review(stream: &mut Stream, base: &Snapshot) {
    for _ in 0..32 {
        match stream.poll(base).unwrap() {
            DeliveryStep::Event(Event::Reviewing(_)) => {
                assert_eq!(stream.preview().unwrap().after, "service_healthy");
                return;
            }
            DeliveryStep::Event(Event::Receiving | Event::Ignored) => {}
            _ => panic!("unexpected stream state"),
        }
    }
    panic!("missing review");
}

fn feed(reader: &mut Reader, mut bytes: &[u8]) -> Result<Turn, Failure> {
    let mut state = Turn::Yield;
    while !bytes.is_empty() {
        let before = bytes.len();
        state = reader.turn(&mut bytes)?;
        assert!(before - bytes.len() <= CHUNK_BYTES);
        if state != Turn::Yield {
            assert!(bytes.is_empty());
            break;
        }
        assert!(before > bytes.len());
    }
    Ok(state)
}

struct Stall;
impl Read for Stall {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(ErrorKind::WouldBlock.into())
    }
}

#[test]
fn one_byte_reads_and_nonblocking_stalls_keep_every_partial_boundary() {
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    let bytes = [
        frame(4, 0, 0, &[0, 5, 0, 0, 64, 0]),
        frame(4, 1, 0, &[]),
        frame(1, 8, 1, &[&[2][..], &VALID[..4], &[0, 0]].concat()),
        frame(9, 4, 1, &VALID[4..]),
        frame(0, 0, 1, &[]),
        frame(6, 0, 0, &[0; 8]),
        frame(0, 8, 1, &[&[1][..], &data(), &[0]].concat()),
    ]
    .concat();
    for byte in bytes.chunks(1) {
        assert_eq!(feed(&mut reader, byte), Ok(Turn::Yield));
        let counters = (reader.filled, reader.charged, reader.frames, reader.credit);
        assert_eq!(reader.turn(&mut Stall), Ok(Turn::Yield));
        assert_eq!(
            (reader.filled, reader.charged, reader.frames, reader.credit),
            counters
        );
    }
    drain(&mut r.stream, &r.base);
    assert!(r.stream.preview().is_none());
    assert_eq!(reader.frames, 7);
    assert_eq!(reader.credit, data().len());
    assert_eq!(reader.charged, bytes.len());
    assert_eq!(reader.control.scheduled, SETUP + HEADER + 8);
    assert_eq!(feed(&mut reader, &frame(0, 1, 1, &[])), Ok(Turn::Complete));
    review(&mut r.stream, &r.base);
}

#[test]
fn reject_wrong_stream_trailers_resets_and_invalid_lengths_before_payload() {
    for bad in [
        frame(0, 1, 0, b"x"),
        frame(0, 0, 3, b"x"),
        frame(0, 2, 1, b"x"),
        frame(0, 8, 1, &[]),
        frame(1, 5, 1, b"trailer"),
        frame(9, 4, 1, b"x"),
        frame(6, 0, 1, &[0; 8]),
        frame(6, 0, 0, &[0; 7]),
        frame(3, 0, 1, &[0; 4]),
    ] {
        let mut r = replay();
        let mut reader = Reader::open(r.input).unwrap();
        feed(&mut reader, &setup()).unwrap();
        feed(&mut reader, &frame(0, 0, 1, &data())).unwrap();
        drain(&mut r.stream, &r.base);
        let mut source = bad.as_slice();
        assert_eq!(reader.turn(&mut source), Err(FRAMING));
        assert_eq!(source.len(), bad.len() - HEADER);
        assert_eq!(reader.turn(&mut source), Err(Failure::NotRunning));
        assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
        assert!(r.stream.preview().is_none());
    }
}

#[test]
fn invalid_padding_never_reaches_the_queue() {
    for bytes in [b"\x01".as_slice(), b"\x02\x00", b"\x01\x01"] {
        let mut r = replay();
        let mut reader = Reader::open(r.input).unwrap();
        feed(&mut reader, &setup()).unwrap();
        drain(&mut r.stream, &r.base);
        assert_eq!(feed(&mut reader, &frame(0, 9, 1, bytes)), Err(FRAMING));
        assert_eq!(reader.credit, 0);
        assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
    }
}

#[test]
fn debit_padding_but_never_return_content_credit_on_a_blocked_stop() {
    for pad in [0, 1, 255] {
        let overhead = 1 + usize::from(pad);
        let mut content = full_frame();
        content[overhead] = b':';
        let mut bytes = vec![pad];
        bytes.extend_from_slice(&content[overhead..]);
        bytes.resize(FRAME, 0);
        for mode in 0..3 {
            let mut r = replay();
            let mut reader = Reader::open(r.input).unwrap();
            feed(&mut reader, &setup()).unwrap();
            assert_eq!(
                feed(&mut reader, &frame(0, 9, 1, &bytes)),
                Ok(Turn::Blocked)
            );
            match mode {
                0 => r.stream.cancel(),
                1 => {
                    r._host.sign_out();
                }
                _ => {
                    r.elapsed
                        .store(Limits::default().elapsed.as_secs(), Ordering::Release);
                    assert_eq!(r.stream.tick(&r.base), Ok(State::Paused(Pause::TimeLimit)));
                }
            }
            let mut late = b"late".as_slice();
            assert_eq!(reader.turn(&mut late), Err(Failure::NotRunning));
            assert_eq!(late, b"late");
            assert!(reader.pending.is_none());
            assert_eq!(reader.stream.remaining, overhead);
            assert_eq!(reader.connection.unclaimed, overhead);
            assert_eq!(reader.credit, 0);
            assert_eq!(r.closed.load(Ordering::Acquire), 1);
            assert!(r.stream.preview().is_none());
        }
    }
}

#[test]
fn truncation_after_the_event_cannot_release_a_proposal() {
    let last = frame(0, 9, 1, &[2, 0, 0]);
    for cut in 0..last.len() {
        let mut r = replay();
        let mut reader = Reader::open(r.input).unwrap();
        feed(&mut reader, &setup()).unwrap();
        feed(&mut reader, &frame(0, 0, 1, &data())).unwrap();
        drain(&mut r.stream, &r.base);
        feed(&mut reader, &last[..cut]).unwrap();
        assert_eq!(reader.turn(&mut io::empty()), Err(Failure::Interrupted));
        assert_eq!(feed(&mut reader, &last[cut..]), Err(Failure::NotRunning));
        assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
        assert!(r.stream.preview().is_none());
    }
}

#[test]
fn enforce_lower_encoded_and_remaining_stream_limits_at_the_envelope() {
    let r = configured(Settings {
        header_limit: 128,
        ..Settings::STRICT
    });
    let mut reader = Reader::open(r.input).unwrap();
    for bytes in [
        frame(4, 0, 0, &[]),
        frame(4, 1, 0, &[]),
        frame(1, 0, 1, VALID),
    ] {
        feed(&mut reader, &bytes).unwrap();
    }
    let extra = 128 - VALID.len() + 1;
    let bytes = frame(9, 4, 1, &vec![0; extra]);
    let mut source = bytes.as_slice();
    assert_eq!(reader.turn(&mut source), Err(INVALID));
    assert_eq!(source.len(), extra);
    let r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    feed(&mut reader, &frame(0, 0, 1, b":\n")).unwrap();
    let bytes = frame(0, 1, 1, &full_frame());
    let mut source = bytes.as_slice();
    assert_eq!(reader.turn(&mut source), Err(Failure::SizeLimit));
    assert_eq!(source.len(), FRAME);
}

#[test]
fn stalled_read_cannot_renew_either_deadline() {
    for before_ack in [true, false] {
        let clock = Arc::new(AtomicU64::new(0));
        let now = clock.clone();
        let mut r = with_setup_clock(
            Settings::STRICT,
            || {},
            move || Duration::from_secs(now.load(Ordering::Acquire)),
        );
        let mut reader = Reader::open(r.input).unwrap();
        if before_ack {
            feed(&mut reader, &frame(4, 0, 0, &[])).unwrap();
        } else {
            feed(&mut reader, &setup()).unwrap();
            drain(&mut r.stream, &r.base);
            feed(&mut reader, &frame(0, 1, 1, &data())[..HEADER + 1]).unwrap();
        }
        for t in 1..IDLE_LIMIT.as_secs() {
            clock.store(t, Ordering::Release);
            r.elapsed.store(t, Ordering::Release);
            assert_eq!(reader.turn(&mut Stall), Ok(Turn::Yield));
            assert_eq!(r.stream.tick(&r.base), Ok(State::Running));
        }
        if before_ack {
            clock.store(IDLE_LIMIT.as_secs(), Ordering::Release);
        } else {
            r.elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
            assert_eq!(r.stream.tick(&r.base), Err(Failure::Interrupted));
        }
        assert_eq!(reader.turn(&mut Stall), Err(Failure::NotRunning));
        assert_eq!(r.closed.load(Ordering::Acquire), 1);
        assert!(r.stream.preview().is_none());
    }
}

#[test]
fn cancellation_during_the_last_read_discards_the_result() {
    struct Stop<'a>(&'a mut Stream);
    impl Read for Stop<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            out.copy_from_slice(&data());
            self.0.cancel();
            Ok(out.len())
        }
    }
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    feed(&mut reader, &frame(0, 1, 1, &data())[..HEADER]).unwrap();
    assert_eq!(
        reader.turn(&mut Stop(&mut r.stream)),
        Err(Failure::NotRunning)
    );
    assert_eq!(reader.credit, 0);
    assert_eq!(r.closed.load(Ordering::Acquire), 1);
    assert!(r.stream.preview().is_none());
}

#[test]
fn stop_at_input_and_control_ceilings_even_after_a_complete_model_event() {
    for limit in 0..3 {
        for over in [true, false] {
            let mut r = replay();
            let mut reader = Reader::open(r.input).unwrap();
            feed(&mut reader, &setup()).unwrap();
            feed(&mut reader, &frame(0, 0, 1, &data())).unwrap();
            drain(&mut r.stream, &r.base);
            // Position the independent budget counters immediately before
            // the last envelope. The scripted driver covers whole runs.
            let extra = usize::from(over);
            match limit {
                0 => reader.frames = FRAMES - 1 + extra,
                1 => reader.charged = PLAINTEXT - HEADER + extra,
                _ => reader.control.scheduled = CONTROL_OUTPUT - GOAWAY + extra,
            }
            let last = frame(0, 1, 1, &[]);
            let mut source = last.as_slice();
            if over {
                assert_eq!(reader.turn(&mut source), Err(Failure::SizeLimit));
                assert_eq!(source.len(), if limit == 2 { 0 } else { HEADER });
                assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
                assert!(r.stream.preview().is_none());
            } else {
                assert_eq!(reader.turn(&mut source), Ok(Turn::Complete));
                review(&mut r.stream, &r.base);
            }
            assert_eq!(r.closed.load(Ordering::Acquire), 1);
        }
    }
}

#[test]
fn charge_each_ping_and_stop_before_the_first_unaffordable_payload() {
    let r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    let ping = frame(6, 0, 0, &[0; 8]);
    let allowed = (CONTROL_OUTPUT - SETUP) / ping.len();
    for _ in 0..allowed {
        assert_eq!(feed(&mut reader, &ping), Ok(Turn::Yield));
    }
    let mut source = ping.as_slice();
    assert_eq!(reader.turn(&mut source), Err(Failure::SizeLimit));
    assert_eq!(source.len(), 8);
    assert_eq!(reader.control.scheduled, SETUP + allowed * ping.len());
    assert_eq!(r.closed.load(Ordering::Acquire), 1);
}

#[test]
fn declared_length_counts_only_unpadded_data_across_frames() {
    let event = data();
    for delta in [-1, 0, 1] {
        let mut r = replay();
        let mut reader = Reader::open(r.input).unwrap();
        let size = event.len().checked_add_signed(delta).unwrap().to_string();
        // Literal value for static name 28, content-length.
        let block = [VALID, &[0x0f, 13, size.len() as u8], size.as_bytes()].concat();
        for bytes in [
            frame(4, 0, 0, &[]),
            frame(4, 1, 0, &[]),
            frame(1, 4, 1, &block),
            frame(0, 8, 1, &[&[0][..], &event[..1]].concat()),
        ] {
            feed(&mut reader, &bytes).unwrap();
        }
        drain(&mut r.stream, &r.base);
        let last = frame(0, 9, 1, &[&[2][..], &event[1..], &[0, 0]].concat());
        let result = feed(&mut reader, &last);
        if delta == 0 {
            assert_eq!(result, Ok(Turn::Complete));
            assert_eq!(reader.credit, event.len());
            assert_eq!(reader.connection.unclaimed, event.len() + 4);
            review(&mut r.stream, &r.base);
        } else {
            let expected = if delta < 0 {
                FRAMING
            } else {
                Failure::Interrupted
            };
            assert_eq!(result, Err(expected));
            for _ in 0..32 {
                if let Err(reason) = r.stream.poll(&r.base) {
                    assert_eq!(reason, expected);
                    break;
                }
            }
            assert_eq!(r.stream.state(), State::Failed(expected));
            assert!(r.stream.preview().is_none());
        }
    }
}

#[test]
fn maximum_event_body_crosses_both_windows_without_excess_storage() {
    use rustide_editor::agent::responses::framing::MAX_STREAM_BYTES;
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    let mut comment = [b':'; FRAME / 2];
    comment[FRAME / 2 - 1] = b'\n';
    let bytes = frame(0, 0, 1, &comment);
    for _ in 0..(MAX_STREAM_BYTES - FRAME) / comment.len() {
        assert_eq!(feed(&mut reader, &bytes), Ok(Turn::Yield));
        drain(&mut r.stream, &r.base);
    }
    assert_eq!(
        feed(&mut reader, &frame(0, 1, 1, &full_frame())),
        Ok(Turn::Complete)
    );
    assert_eq!(
        reader.control.scheduled,
        SETUP + (255 + 85) * WINDOW_UPDATE + GOAWAY
    );
    assert_eq!(reader.credit, MAX_STREAM_BYTES);
    review(&mut r.stream, &r.base);
    eprintln!(
        "Reader storage {} bytes, {} frame envelopes, {} input bytes, {} scheduled control bytes",
        size_of::<Reader>(),
        reader.frames,
        reader.charged,
        reader.control.scheduled
    );
}

#[test]
fn blocked_first_slice_resumes_at_its_saved_offset_before_the_next_frame() {
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    // Fill the other three slots, then send the largest allowed frame.
    // The retained first chunk must not be sent again on resume.
    for _ in 1..QUEUE_CAPACITY {
        feed(&mut reader, &frame(0, 0, 1, b":\n")).unwrap();
    }
    let before = reader.credit;
    let mut payload = full_frame();
    payload.drain(..before);
    payload[0] = b':';
    assert_eq!(
        feed(&mut reader, &frame(0, 0, 1, &payload)),
        Ok(Turn::Blocked)
    );
    assert_eq!(reader.pending.as_ref().unwrap().accepted, CHUNK_BYTES);
    let end = frame(0, 1, 1, &[]);
    let mut source = end.as_slice();
    assert_eq!(reader.turn(&mut source), Ok(Turn::Blocked));
    assert_eq!(reader.credit, before);
    drain(&mut r.stream, &r.base);
    assert_eq!(reader.turn(&mut source), Ok(Turn::Yield));
    assert_eq!(source.len(), HEADER);
    assert_eq!(reader.credit, FRAME);
    drain(&mut r.stream, &r.base);
    assert!(r.stream.preview().is_none());
    assert_eq!(reader.turn(&mut source), Ok(Turn::Complete));
    review(&mut r.stream, &r.base);
}

#[test]
fn transient_read_errors_yield_once_and_permanent_errors_stop_the_reader() {
    struct Interrupted(usize);
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(if self.0 == 1 {
                ErrorKind::Interrupted
            } else {
                ErrorKind::ConnectionReset
            }
            .into())
        }
    }
    let mut r = replay();
    let mut reader = Reader::open(r.input).unwrap();
    feed(&mut reader, &setup()).unwrap();
    drain(&mut r.stream, &r.base);
    feed(&mut reader, &frame(0, 1, 1, &data())[..HEADER + 7]).unwrap();
    let mut source = Interrupted(0);
    assert_eq!(reader.turn(&mut source), Ok(Turn::Yield));
    assert_eq!(reader.filled, 7);
    assert_eq!(reader.turn(&mut source), Err(Failure::Interrupted));
    assert_eq!(reader.turn(&mut source), Err(Failure::NotRunning));
    assert_eq!(source.0, 2);
    assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
    assert_eq!(r.closed.load(Ordering::Acquire), 1);
}
