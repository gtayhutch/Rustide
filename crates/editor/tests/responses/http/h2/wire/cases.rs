use super::*;

pub(super) fn frame(kind: u8, flags: u8, stream: u32, bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    output.extend_from_slice(&(bytes.len() as u32).to_be_bytes()[1..]);
    output.extend([kind, flags]);
    output.extend(stream.to_be_bytes());
    output.extend_from_slice(bytes);
    output
}

fn ready(input: Response) -> Wire {
    let mut wire = Wire::open(input).unwrap();
    assert_eq!(
        wire.offer(),
        &[
            0, 1, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 4, 0, 0, 64, 0, 0, 6, 0, 0,
            64, 0
        ]
    );
    wire.receive(&frame(4, 0, 0, &[])).unwrap();
    wire.receive(&frame(4, 1, 0, &[])).unwrap();
    wire.start_request().unwrap();
    wire
}

// Table size zero, indexed :status 200, static name 31 with literal value.
pub(super) const VALID: &[u8] = b"\x20\x88\x5f\x11text/event-stream";

#[test]
fn a_split_wire_head_reaches_review_only_after_complete_body() {
    for split in 0..=VALID.len() {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut wire = ready(input);
        wire.receive(&frame(1, 0, 1, &VALID[..split])).unwrap();
        assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
        wire.receive(&frame(9, 4, 1, &VALID[split..])).unwrap();
        assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
        let mut body = wire.finish().unwrap();
        assert_eq!(body.write(&data()), Ok(Flow::Ready));
        drain(&mut stream, &base);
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
fn the_validator_lends_only_the_remaining_decoded_space() {
    let r = configured(Settings {
        header_limit: 140,
        ..Settings::STRICT
    });
    let mut sink = r.input.h2_headers(ENDPOINT, true, 0).unwrap();
    assert_eq!(sink.remaining_field_bytes(), Ok(65));
    for part in [
        H2Part::Fragment {
            payload_bytes: 20,
            end_headers: true,
        },
        H2Part::Status(200),
        H2Part::Name(b"content-type"),
        H2Part::Value(b"text/event-stream"),
        H2Part::EndField,
    ] {
        sink.push(part).unwrap();
    }
    assert_eq!(sink.remaining_field_bytes(), Ok(4));
    sink.push(H2Part::Name(b"x")).unwrap();
    assert_eq!(sink.remaining_field_bytes(), Ok(3));
    sink.push(H2Part::Value(b"abc")).unwrap();
    sink.push(H2Part::EndField).unwrap();
    assert_eq!(sink.remaining_field_bytes(), Ok(0));
    drop(sink.finish().unwrap());
}

fn check_block(settings: Settings, encoded: &[u8], expected: Result<(), Failure>) {
    let mut r = configured(settings);
    let mut wire = ready(r.input);
    wire.receive(&frame(1, 4, 1, encoded)).unwrap();
    let result = wire.finish();
    assert_eq!(result.as_ref().map(|_| ()).map_err(|e| *e), expected);
    assert_eq!(
        wire.receive(&frame(1, 4, 1, VALID)),
        Err(Failure::NotRunning)
    );
    assert_eq!(wire.finish().err(), Some(Failure::NotRunning));
    if let Err(reason) = expected {
        assert_eq!(r.stream.poll(&r.base), Err(reason));
        assert!(r.stream.preview().is_none());
        assert_eq!(r.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn literal_names_and_values_use_huffman_in_all_three_indexing_modes() {
    // Encoded :status, 200, content-type and text/event-stream.
    let status = b"\x20\x10\x85\xb8\x84\x8d\x36\xa3\x82\x10\x01";
    let media = b"\x89\x21\xea\x49\x6a\x4a\xc9\xf5\x59\x7f\x8c\x49\x7c\xa5\x82\xf7\x2d\x49\x59\x09\xb0\xa3\xa7";
    for kind in [0, 0x10, 0x40] {
        let bytes = [status.as_slice(), &[kind], media].concat();
        check_block(Settings::STRICT, &bytes, Ok(()));
        for split in 0..=bytes.len() {
            let r = replay();
            let mut wire = ready(r.input);
            let padded = [&[2u8][..], &bytes[..split], &[0, 0]].concat();
            wire.receive(&frame(1, 8, 1, &padded)).unwrap();
            wire.receive(&frame(9, 4, 1, &bytes[split..])).unwrap();
            drop(wire.finish().unwrap());
        }
    }
}

#[test]
fn require_the_settings_handshake_before_the_only_request() {
    let settings = frame(4, 0, 0, &[0, 5, 0, 0, 64, 0]);
    let ack = frame(4, 1, 0, &[]);
    let headers = frame(1, 4, 1, VALID);
    for bad in [
        vec![ack.clone()],
        vec![headers.clone()],
        vec![frame(4, 0, 1, &[])],
        vec![frame(4, 0, 0, &[0; 5])],
        vec![frame(4, 0, 0, &[0; 102])],
        vec![frame(4, 0, 0, &[0, 2, 0, 0, 0, 1])],
        vec![frame(4, 0, 0, &[0, 3, 0, 0, 0, 0])],
        vec![frame(4, 0, 0, &[0, 4, 128, 0, 0, 0])],
        vec![frame(4, 0, 0, &[0, 5, 0, 0, 63, 255])],
        vec![settings.clone(), headers.clone()],
        vec![settings.clone(), frame(4, 1, 0, &[0; 6])],
        vec![settings.clone(), ack.clone(), headers],
    ] {
        let mut r = replay();
        let mut wire = Wire::open(r.input).unwrap();
        assert_eq!(bad.iter().try_for_each(|f| wire.receive(f)), Err(INVALID));
        assert_eq!(wire.start_request(), Err(Failure::NotRunning));
        assert_eq!(r.stream.poll(&r.base), Err(INVALID));
    }
    for stop in [0, 1, 2] {
        let r = replay();
        let mut wire = Wire::open(r.input).unwrap();
        for f in [&settings, &ack].into_iter().take(stop) {
            wire.receive(f).unwrap();
        }
        if stop == 2 {
            wire.start_request().unwrap();
        }
        assert_eq!(wire.start_request(), Err(INVALID));
        assert_eq!(wire.receive(&ack), Err(Failure::NotRunning));
    }
}

#[test]
fn fail_closed_on_bad_frame_boundaries_flags_or_padding() {
    let mut short = frame(1, 4, 1, VALID);
    short.pop();
    for bad in [
        vec![0; 8],
        short,
        frame(1, 4, 1, &[0; FRAME + 1]),
        frame(1, 4, 3, VALID),
        frame(1, 5, 1, VALID),
        frame(1, 36, 1, VALID),
        frame(9, 4, 1, VALID),
        frame(1, 12, 1, &[]),
        frame(1, 12, 1, &[2, 0]),
        frame(1, 12, 1, &[1, 1]),
    ] {
        let r = replay();
        let mut wire = ready(r.input);
        assert_eq!(wire.receive(&bad), Err(INVALID));
        assert_eq!(wire.used, 0);
        assert_eq!(wire.finish().err(), Some(Failure::NotRunning));
        assert_eq!(r.closed.load(Ordering::Acquire), 1);
    }
    for bad in [
        frame(6, 0, 0, &[0; 8]),
        frame(1, 4, 1, VALID),
        frame(9, 4, 3, &[]),
        frame(9, 12, 1, &[]),
    ] {
        let r = replay();
        let mut wire = ready(r.input);
        wire.receive(&frame(1, 0, 1, VALID)).unwrap();
        assert_eq!(wire.receive(&bad), Err(INVALID));
    }
}

#[test]
fn charge_padding_and_empty_continuations_before_buffering() {
    let r = configured(Settings {
        header_limit: 105,
        ..Settings::STRICT
    });
    let mut wire = ready(r.input);
    let mut padded = [vec![83], VALID.to_vec()].concat();
    padded.resize(105, 0);
    wire.receive(&frame(1, 8, 1, &padded)).unwrap();
    assert_eq!(wire.receive(&frame(9, 4, 1, &[0])), Err(INVALID));
    assert_eq!(wire.used, VALID.len());
    for last in [false, true] {
        let r = replay();
        let mut wire = ready(r.input);
        wire.receive(&frame(1, 0, 1, VALID)).unwrap();
        for _ in 2..http::MAX_H2_FRAGMENTS {
            wire.receive(&frame(9, 0, 1, &[])).unwrap();
        }
        let result = wire.receive(&frame(9, if last { 4 } else { 0 }, 1, &[]));
        if last {
            result.unwrap();
            drop(wire.finish().unwrap());
        } else {
            assert_eq!(result, Err(INVALID));
        }
    }
    let r = replay();
    let mut wire = ready(r.input);
    wire.receive(&frame(1, 0, 1, VALID)).unwrap();
    assert_eq!(wire.finish().err(), Some(INVALID));
}

#[test]
fn reject_dynamic_references_repeated_updates_and_invalid_pseudo_fields() {
    for bad in [
        &VALID[1..],
        b"\x21\x88",
        b"\x20\x20\x88",
        b"\x20\x80",
        b"\x20\xbe",
        b"\x20\x82",
        b"\x20\x08\x03+00",
        b"\x20\x08\x042000",
        b"\x20\x08\x0220",
    ] {
        check_block(Settings::STRICT, bad, Err(INVALID));
    }
    for suffix in [
        b"\xbe".as_slice(),
        b"\x7e\x00",
        b"\x20",
        b"\x88",
        b"\x10\x00\x00",
        b"\x00\x01X\x00",
        b"\x00\x01x\x01 ",
        b"\x00\x01x\x02a\t",
        b"\x00\x01x\x02a",
        b"\x00\x01x\x81\xff",
        b"\x00\x01x\x81\x00",
        b"\x00\x01x\x84\xff\xff\xff\xff",
        b"\x0f\x80\x00",
        b"\xff\xff\xff\xff",
    ] {
        check_block(Settings::STRICT, &[VALID, suffix].concat(), Err(INVALID));
    }
}

#[test]
fn keep_classified_response_failures_when_wire_decoding_stops() {
    for (encoded, reason) in [
        (b"\x20\x08\x03302".as_slice(), Rejection::Redirect),
        (b"\x20\x08\x03401", Rejection::Denied),
        (b"\x20\x08\x03429", Rejection::Limited),
        (b"\x20\x88\x9f", Rejection::MediaType),
        (b"\x20\x88\xb9", Rejection::Framing),
        (b"\x20\x88\xae", Rejection::Redirect),
    ] {
        check_block(Settings::STRICT, encoded, Err(Failure::Http(reason)));
    }
    check_block(
        Settings::STRICT,
        &[VALID, &VALID[2..]].concat(),
        Err(Failure::Http(Rejection::MediaType)),
    );
}

// HPACK 0 is five zero bits. At most seven one bits may pad the last byte.
fn zeros(count: usize) -> Vec<u8> {
    let bits = count * 5;
    let mut bytes = vec![0; bits.div_ceil(8)];
    if !bits.is_multiple_of(8) {
        *bytes.last_mut().unwrap() = (1 << (8 - bits % 8)) - 1;
    }
    bytes
}

#[test]
fn enforce_the_smallest_available_output_slice_before_expansion() {
    let exact = Settings {
        header_limit: 140,
        ..Settings::STRICT
    };
    for (count, expect) in [(3, Ok(())), (4, Err(INVALID))] {
        let value = zeros(count);
        let field = [VALID, b"\x00\x01x", &[128 + value.len() as u8], &value].concat();
        check_block(exact, &field, expect);
    }
    for (count, expect) in [(4095, Ok(())), (4096, Err(INVALID))] {
        let value = zeros(count);
        assert_eq!(value.len(), 2560);
        let field = [VALID, b"\x00\x01x\xff\x81\x13", &value].concat();
        check_block(Settings::STRICT, &field, expect);
    }

    // A valid prefix can consume exactly the last ordinary field slot.
    let mut full = VALID.to_vec();
    full.extend([0x8f; http::MAX_FIELDS - 1]);
    check_block(Settings::STRICT, &full, Ok(()));
    full.push(0x8f);
    check_block(Settings::STRICT, &full, Err(INVALID));
}

#[test]
fn integer_and_huffman_examples_and_terminal_padding() {
    // RFC 7541 Appendices C.1.2 and C.4.1.
    assert_eq!(hpack::integer(&mut &[31, 154, 10][..], 5), Ok(1337));
    assert_eq!(
        hpack::integer(&mut &[127, 129, 127][..], 7),
        Ok(MAX_HEADER_BYTES)
    );
    for bytes in [
        &[127, 130, 127][..],
        &[127],
        &[127, 128, 0],
        &[127, 128, 128, 128, 0],
    ] {
        assert_eq!(hpack::integer(&mut &bytes[..], 7), Err(INVALID));
    }
    let domain = b"\xf1\xe3\xc2\xe5\xf2\x3a\x6b\xa0\xab\x90\xf4\xff";
    let mut out = [0; 15];
    assert_eq!(huffman::decode(domain, &mut out, || Ok(())), Ok(15));
    assert_eq!(&out, b"www.example.com");
    for n in 1..=8 {
        let bytes = zeros(n);
        let mut guard = [b'!'; 9];
        assert_eq!(
            huffman::decode(&bytes, &mut guard[..n - 1], || Ok(())),
            Err(INVALID)
        );
        assert_eq!(guard[n - 1], b'!');
        assert_eq!(huffman::decode(&bytes, &mut guard[..n], || Ok(())), Ok(n));
        assert!(guard[..n].iter().all(|&v| v == b'0'));
        assert_eq!(guard[n], b'!');
    }
}

#[test]
fn ack_wait_and_partial_blocks_do_not_reset_the_setup_clock() {
    for wait in [false, true] {
        let seconds = Arc::new(AtomicU64::new(0));
        let clock = seconds.clone();
        let mut r = with_setup_clock(
            Settings::STRICT,
            || {},
            move || Duration::from_secs(clock.load(Ordering::Acquire)),
        );
        let mut wire = Wire::open(r.input).unwrap();
        wire.receive(&frame(4, 0, 0, &[])).unwrap();
        seconds.store(14, Ordering::Release);
        if !wait {
            wire.receive(&frame(4, 1, 0, &[])).unwrap();
            wire.start_request().unwrap();
            wire.receive(&frame(1, 0, 1, VALID)).unwrap();
        }
        seconds.store(15, Ordering::Release);
        let late = if wait {
            frame(4, 1, 0, &[])
        } else {
            frame(9, 4, 1, &[])
        };
        assert_eq!(wire.receive(&late), Err(Failure::NotRunning));
        assert_eq!(wire.finish().err(), Some(Failure::NotRunning));
        assert_eq!(r.stream.poll(&r.base), Err(Failure::Interrupted));
        assert_eq!(r.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn cancellation_and_sign_out_stop_delivery_before_ack_or_final_decode() {
    for stage in 0..3 {
        for revoke in [true, false] {
            let mut r = replay();
            let mut wire = Wire::open(r.input).unwrap();
            wire.receive(&frame(4, 0, 0, &[])).unwrap();
            if stage != 0 {
                wire.receive(&frame(4, 1, 0, &[])).unwrap();
                wire.start_request().unwrap();
                wire.receive(&frame(1, if stage == 2 { 4 } else { 0 }, 1, VALID))
                    .unwrap();
            }
            if revoke {
                r._host.sign_out();
            } else {
                r.stream.cancel();
            }
            if stage == 0 {
                assert_eq!(wire.receive(&frame(4, 1, 0, &[])), Err(Failure::NotRunning));
            } else if stage == 1 {
                assert_eq!(wire.receive(&frame(9, 4, 1, &[])), Err(Failure::NotRunning));
            }
            assert_eq!(wire.finish().err(), Some(Failure::NotRunning));
            assert_eq!(
                wire.receive(&frame(1, 4, 1, VALID)),
                Err(Failure::NotRunning)
            );
            if revoke {
                assert_eq!(r.stream.poll(&r.base), Err(Failure::PermissionRevoked));
            }
            assert!(r.stream.preview().is_none());
            assert_eq!(r.closed.load(Ordering::Acquire), 1);
        }
    }
}

#[test]
fn stop_within_one_huffman_chunk_even_when_output_is_sparse() {
    use std::time::Instant;
    let mut maximum = Duration::ZERO;
    // Issue a stop just after a successful liveness check. Even the longest
    // codes must poll again after at most 512 bits. No timing assertion.
    for (mut input, emitted) in [([0; 128], 102), ([0xff; 128], 17)] {
        if emitted == 17 {
            // 0x0a has code 3ffffffc. Repeat its thirty bits.
            for bit in 0..1024 {
                if bit % 30 >= 28 {
                    input[bit / 8] &= !(128 >> (bit % 8));
                }
            }
        }
        for _ in 0..50 {
            let mut r = replay();
            let sink = r.input.h2_headers(ENDPOINT, true, 0).unwrap();
            let mut scratch = [0; 256];
            let mut start = None;
            let result = huffman::decode(&input, &mut scratch, || {
                sink.remaining_field_bytes()?;
                r.stream.cancel();
                start = Some(Instant::now());
                Ok(())
            });
            maximum = maximum.max(start.unwrap().elapsed());
            assert_eq!(result, Err(Failure::NotRunning));
            assert_eq!(
                scratch.iter().take_while(|&&byte| byte != 0).count(),
                emitted
            );
            assert_eq!(r.closed.load(Ordering::Acquire), 1);
        }
    }
    eprintln!("100 stops after successful check, maximum observed delay {maximum:?}");
}

#[test]
fn a_full_frame_can_fit_both_budgets_with_no_credit_left_for_continuation() {
    let mut block = VALID.to_vec();
    // 4,080 Huffman bytes for each 3,264-byte value, four '!' per five bytes.
    for _ in 0..4 {
        block.extend_from_slice(b"\x00\x01x\xff\xf1\x1e");
        block.extend_from_slice(&[0xfe, 0x3f, 0x8f, 0xe3, 0xf8].repeat(816));
    }
    let pad = u8::try_from(FRAME - block.len() - 1).unwrap();
    let mut payload = vec![pad];
    payload.extend_from_slice(&block);
    payload.resize(FRAME, 0);
    for extra in [true, false] {
        let r = replay();
        let mut wire = ready(r.input);
        wire.receive(&frame(1, 8, 1, &payload)).unwrap();
        assert_eq!(wire.used, block.len());
        if extra {
            assert_eq!(wire.receive(&frame(9, 4, 1, &[0x8f])), Err(INVALID));
            assert_eq!(wire.used, block.len());
        } else {
            wire.receive(&frame(9, 4, 1, &[])).unwrap();
            drop(wire.finish().unwrap());
        }
    }
}
