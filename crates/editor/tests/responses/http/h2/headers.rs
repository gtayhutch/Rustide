//! Script decoder callbacks without a socket, HPACK implementation or account.
use super::*;
use http::{
    H2Headers,
    H2Part::{self, *},
    MAX_FIELD_BYTES, MAX_FIELDS, MAX_H2_FRAGMENTS, MAX_HEADER_BYTES,
};

const INVALID: Failure = Failure::Http(Rejection::Headers);

fn fragment(payload_bytes: usize, end_headers: bool) -> H2Part<'static> {
    Fragment {
        payload_bytes,
        end_headers,
    }
}

fn typed(input: Response, bytes: usize, last: bool) -> H2Headers {
    let mut headers = input.h2_headers(ENDPOINT, true, 0).unwrap();
    for part in [
        fragment(bytes, last),
        Status(200),
        Name(b"content-type"),
        Value(b"text/event-stream"),
        EndField,
    ] {
        headers.push(part).unwrap();
    }
    headers
}

#[test]
fn continuation_inside_a_field_and_bytewise_expansion_release_only_a_clean_review() {
    let Replay {
        _host,
        base,
        mut stream,
        input,
        closed,
        ..
    } = replay();
    let mut headers = input.h2_headers(ENDPOINT, true, 0).unwrap();
    headers.push(fragment(7, false)).unwrap();
    headers.push(Status(200)).unwrap();
    for byte in b"content-type".chunks(1) {
        headers.push(Name(byte)).unwrap();
    }
    let (first, tail) = b"text/event-stream".split_at(9);
    headers.push(Value(first)).unwrap();
    assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
    headers.push(fragment(17, true)).unwrap();
    for byte in tail.chunks(1) {
        headers.push(Value(byte)).unwrap();
    }
    headers.push(EndField).unwrap();
    assert_eq!(stream.poll(&base), Ok(DeliveryStep::Waiting));
    let mut body = headers.finish().unwrap();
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

#[test]
fn reserve_whole_payloads_before_decode_and_charge_empty_continuations() {
    for limit in [128, MAX_HEADER_BYTES] {
        for extra in [0, 1, usize::MAX] {
            let mut replay = configured(Settings {
                header_limit: limit,
                ..Settings::STRICT
            });
            let mut headers = typed(replay.input, limit, false);
            for _ in 2..MAX_H2_FRAGMENTS {
                headers.push(fragment(0, false)).unwrap();
            }
            let last = headers.push(fragment(extra, true));
            if extra == 0 {
                last.unwrap();
                assert!(headers.finish().is_ok());
            } else {
                assert_eq!(last, Err(INVALID));
                assert_eq!(headers.push(fragment(0, true)), Err(Failure::NotRunning));
                assert_eq!(headers.finish().err(), Some(Failure::NotRunning));
                assert_eq!(replay.stream.poll(&replay.base), Err(INVALID));
                assert_eq!(replay.closed.load(Ordering::Acquire), 1);
            }
        }
    }
    let replay = replay();
    let mut headers = typed(replay.input, 32, false);
    for _ in 2..MAX_H2_FRAGMENTS {
        headers.push(fragment(0, false)).unwrap();
    }
    // A seventh nonfinal payload can never leave room for the final one.
    assert_eq!(headers.push(fragment(0, false)), Err(INVALID));
    assert_eq!(headers.push(fragment(0, true)), Err(Failure::NotRunning));
}

#[test]
fn stop_before_copying_the_first_excess_expanded_byte_or_field() {
    let limit = 42 + TYPE.0.len() + TYPE.1.len() + 32 + 32 + 3 + 1;
    for extra in [false, true] {
        let replay = configured(Settings {
            header_limit: limit,
            ..Settings::STRICT
        });
        let mut headers = typed(replay.input, 8, true);
        headers.push(Name(b"x")).unwrap();
        headers.push(Value(b"12")).unwrap();
        if extra {
            assert_eq!(headers.push(Value(b"3")), Err(INVALID));
            assert_eq!(headers.push(EndField), Err(Failure::NotRunning));
        } else {
            headers.push(EndField).unwrap();
            assert!(headers.finish().is_ok());
        }
    }
    let first = replay();
    let mut headers = typed(first.input, 18, true);
    headers.push(Name(b"x")).unwrap();
    headers.push(Value(&[b'a'; MAX_FIELD_BYTES - 1])).unwrap();
    assert_eq!(headers.push(Value(b"b")), Err(INVALID));

    let second = replay();
    let mut headers = typed(second.input, 47, true);
    for _ in 1..MAX_FIELDS {
        headers.push(Name(b"x")).unwrap();
        headers.push(EndField).unwrap();
    }
    assert_eq!(headers.push(Name(b"x")), Err(INVALID));
}

#[test]
fn refuse_incomplete_or_ambiguous_blocks_and_never_reopen_on_late_input() {
    for parts in [
        vec![Status(200)],
        vec![fragment(0, true), Status(200)],
        vec![fragment(1, true), fragment(1, true)],
        vec![fragment(1, true), Name(b"x")],
        vec![fragment(1, true), Status(200), Status(200)],
        vec![fragment(1, true), Status(200), Value(b"private")],
        vec![fragment(1, true), Status(200), EndField],
        vec![fragment(1, true), Status(200), Name(b"")],
        vec![fragment(1, true), Status(200), Name(b"x"), Value(b"")],
        vec![
            fragment(1, true),
            Status(200),
            Name(b"x"),
            Value(b"y"),
            Name(b"z"),
        ],
        vec![
            fragment(1, true),
            Status(200),
            Name(b"x"),
            Value(b"\xff"),
            EndField,
        ],
        vec![fragment(1, true), Status(200), Name(b":status"), EndField],
    ] {
        let mut replay = replay();
        let mut headers = replay.input.h2_headers(ENDPOINT, true, 0).unwrap();
        assert_eq!(
            parts.into_iter().try_for_each(|p| headers.push(p)),
            Err(INVALID)
        );
        assert_eq!(headers.push(Status(200)), Err(Failure::NotRunning));
        assert_eq!(headers.finish().err(), Some(Failure::NotRunning));
        assert_eq!(replay.stream.poll(&replay.base), Err(INVALID));
        assert_eq!(replay.closed.load(Ordering::Acquire), 1);
        assert!(replay.stream.preview().is_none());
    }
    for last in [false, true] {
        let mut replay = replay();
        let mut headers = typed(replay.input, 32, last);
        if last {
            headers.push(Name(b"unfinished")).unwrap();
        }
        assert_eq!(headers.finish().err(), Some(INVALID));
        assert_eq!(replay.stream.poll(&replay.base), Err(INVALID));
    }
}

#[test]
fn preserve_peer_checks_redirects_duplicate_fields_and_length_validation() {
    for (endpoint, tls, hops, expected) in [
        ("https://private.invalid", true, 0, Rejection::Destination),
        (ENDPOINT, false, 0, Rejection::Destination),
        (ENDPOINT, true, 1, Rejection::Redirect),
    ] {
        let mut replay = replay();
        assert_eq!(
            replay.input.h2_headers(endpoint, tls, hops).err(),
            Some(Failure::Http(expected))
        );
        assert_eq!(
            replay.stream.poll(&replay.base),
            Err(Failure::Http(expected))
        );
    }
    for (name, value, expected) in [
        ("content-type", TYPE.1, Rejection::MediaType),
        ("location", "private", Rejection::Redirect),
        ("content-length", "3,4", Rejection::Framing),
    ] {
        let mut replay = replay();
        let mut headers = typed(replay.input, 32, true);
        headers.push(Name(name.as_bytes())).unwrap();
        headers.push(Value(value.as_bytes())).unwrap();
        assert_eq!(headers.push(EndField), Err(Failure::Http(expected)));
        assert_eq!(
            replay.stream.poll(&replay.base),
            Err(Failure::Http(expected))
        );
    }
}

#[test]
fn stop_a_section_in_progress_without_renewing_idle_time() {
    for stop in 0..3 {
        let Replay {
            mut _host,
            base,
            mut stream,
            input,
            closed,
            elapsed,
        } = replay();
        let mut headers = typed(input, 21, false);
        headers.push(Name(b"x")).unwrap();
        match stop {
            0 => stream.cancel(),
            1 => {
                _host.sign_out();
                assert_eq!(stream.poll(&base), Err(Failure::PermissionRevoked));
            }
            _ => {
                elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
                assert_eq!(stream.tick(&base), Err(Failure::Interrupted));
            }
        }
        assert_eq!(headers.push(fragment(1, true)), Err(Failure::NotRunning));
        assert_eq!(headers.push(Value(b"late")), Err(Failure::NotRunning));
        assert_eq!(headers.finish().err(), Some(Failure::NotRunning));
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert!(stream.preview().is_none());
    }
}
