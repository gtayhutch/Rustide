#[path = "http/h2.rs"]
mod h2;
#[path = "http/setup.rs"]
mod setup;

use super::*;
use rustide_editor::agent::responses::{
    DeliveryStep,
    credentials::{Account, CredentialHost, Permit},
    http::{self, Head, Protocol, Rejection, Response, Settings},
};
use std::sync::mpsc::sync_channel;

const TYPE: (&str, &str) = ("Content-Type", "text/event-stream");

fn head<'a>(fields: &'a [(&'a str, &'a str)]) -> Head<'a> {
    Head {
        endpoint: ENDPOINT,
        verified_tls: true,
        redirects: 0,
        protocol: Protocol::Http2,
        status: 200,
        fields,
    }
}

struct Replay {
    _host: CredentialHost,
    base: Snapshot,
    stream: Stream,
    input: Response,
    closed: Arc<AtomicU64>,
    elapsed: Arc<AtomicU64>,
}

fn replay() -> Replay {
    configured(Settings::STRICT)
}

fn configured(settings: Settings) -> Replay {
    with_wake(settings, || {})
}

fn with_wake(settings: Settings, wake: impl Fn() + Send + Sync + Clone + 'static) -> Replay {
    with_setup_clock(settings, wake, || Duration::ZERO)
}

fn with_setup_clock(
    settings: Settings,
    wake: impl Fn() + Send + Sync + Clone + 'static,
    clock: impl Fn() -> Duration + Send + Sync + 'static,
) -> Replay {
    let mut host = CredentialHost::with_clock(clock);
    let (tx, rx) = sync_channel(1);
    let closed = Arc::new(AtomicU64::new(0));
    let count = closed.clone();
    host.select(
        Account::new("user", "org", "project", "service").unwrap(),
        Duration::from_secs(120),
        move |_| {
            let tx = tx.clone();
            let count = count.clone();
            let wake = wake.clone();
            Permit::http(
                settings,
                move || {
                    count.fetch_add(1, Ordering::AcqRel);
                    wake();
                },
                move |request, response| {
                    assert_eq!(request.endpoint(), ENDPOINT);
                    assert_eq!(request.remaining(), Duration::from_secs(120));
                    assert_eq!(request.model(), MODEL);
                    assert!(request.body().contains("service_started"));
                    tx.try_send(response).map_err(|_| Access::Unavailable)
                },
            )
        },
    )
    .unwrap();
    let base = Document::new(TEXT).snapshot();
    let elapsed = Arc::new(AtomicU64::new(0));
    let clock = elapsed.clone();
    let prompt = Disclosure::with_clock(
        &base,
        13..28,
        GOAL,
        &[],
        Limits::default(),
        host.broker().unwrap(),
        move || Duration::from_secs(clock.load(Ordering::Acquire)),
    )
    .unwrap();
    let stream = prompt.confirm(&base, 13..28).unwrap();
    Replay {
        _host: host,
        base,
        stream,
        input: rx.try_recv().unwrap(),
        closed,
        elapsed,
    }
}

#[test]
fn redirects_never_reach_the_decoder_even_with_a_valid_edit_available() {
    for code in 300..400 {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut response = head(&[TYPE, ("Location", "https://untrusted.invalid/private")]);
        response.status = code;
        assert!(input.begin(response).is_err());
        assert_eq!(stream.poll(&base), Err(Failure::Http(Rejection::Redirect)));
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert!(stream.preview().is_none());
    }
}

fn reject(head: Head<'_>, expected: Failure) {
    let Replay {
        _host,
        base,
        mut stream,
        input,
        closed,
        ..
    } = replay();
    assert_eq!(input.begin(head).err(), Some(expected));
    assert_eq!(closed.load(Ordering::Acquire), 1);
    assert_eq!(stream.poll(&base), Err(expected));
    assert_eq!(stream.state(), State::Failed(expected));
    assert!(stream.preview().is_none());
    assert_eq!(stream.poll(&base), Err(Failure::NotRunning));
    assert!(!format!("{expected} {expected:?}").contains("private"));
}

#[test]
fn policy_rejects_unsafe_defaults_before_any_host_submission() {
    let strict = Settings::STRICT;
    for settings in [
        Settings {
            verify_tls: false,
            ..strict
        },
        Settings {
            redirects: 1,
            ..strict
        },
        Settings {
            retries: 1,
            ..strict
        },
        Settings {
            ambient_proxy: true,
            ..strict
        },
        Settings {
            cookies: true,
            ..strict
        },
        Settings {
            auto_decompress: true,
            ..strict
        },
        Settings {
            header_limit: 0,
            ..strict
        },
        Settings {
            header_limit: http::MAX_HEADER_BYTES + 1,
            ..strict
        },
    ] {
        assert!(matches!(
            Permit::http(settings, || {}, |_, _| panic!()),
            Err(Access::Denied)
        ));
    }
}

#[test]
fn refuse_wrong_peer_status_media_type_and_ambiguous_framing() {
    use Rejection::*;
    let ok = || head(&[TYPE]);
    reject(
        Head {
            redirects: 1,
            ..ok()
        },
        Failure::Http(Redirect),
    );
    reject(
        Head {
            verified_tls: false,
            ..ok()
        },
        Failure::Http(Destination),
    );
    for endpoint in [
        "http://api.openai.com/v1/responses",
        "https://api.openai.com.invalid/v1/responses",
        "https://api.openai.com/v1/responses?private",
        "https://api.openai.com@other.invalid/",
    ] {
        reject(Head { endpoint, ..ok() }, Failure::Http(Destination));
    }
    for (status, reason) in [
        (101, Status),
        (204, Status),
        (206, Status),
        (401, Denied),
        (403, Denied),
        (404, Status),
        (429, Limited),
        (500, Status),
        (503, Status),
    ] {
        reject(Head { status, ..ok() }, Failure::Http(reason));
    }
    for extra in [
        ("Connection", "keep-alive"),
        ("content-Encoding", "gzip"),
        ("transfer-encoding", "chunked"),
        ("content-range", "bytes 0-1/10"),
        ("trailer", "private"),
        ("upgrade", "other"),
        ("te", "trailers"),
    ] {
        reject(head(&[TYPE, extra]), Failure::Http(Framing));
    }
    for length in ["+4", "-8", "", "1, 1", "3 3", "0x80"] {
        reject(
            head(&[TYPE, ("Content-Length", length)]),
            Failure::Http(Framing),
        );
    }
    let length = ("Content-Length", "12");
    let chunked = ("Transfer-Encoding", "chunked");
    reject(
        head(&[TYPE, length, ("content-LENGTH", "12")]),
        Failure::Http(Framing),
    );
    for fields in [
        vec![TYPE],
        vec![TYPE, length, chunked],
        vec![TYPE, chunked, length],
        vec![TYPE, chunked, chunked],
        vec![TYPE, ("Transfer-Encoding", "gzip, chunked")],
    ] {
        reject(
            Head {
                protocol: Protocol::Http11,
                ..head(&fields)
            },
            Failure::Http(Framing),
        );
    }
    reject(head(&[]), Failure::Http(MediaType));
    reject(
        head(&[TYPE, ("CONTENT-TYPE", TYPE.1)]),
        Failure::Http(MediaType),
    );
    for bad in [
        "text/plain",
        "text/event-stream, text/plain",
        "text/event-stream;charset=latin1",
        "text/event-stream; charset=utf-8; charset=utf-8",
        "text/event-stream;private",
    ] {
        reject(head(&[("Content-Type", bad)]), Failure::Http(MediaType));
    }
}

#[test]
fn headers_have_individual_and_total_byte_and_count_limits() {
    use http::{MAX_FIELD_BYTES, MAX_FIELDS, MAX_HEADER_BYTES};
    for bad in [
        ("", "v"),
        ("name:", "v"),
        ("bad key", "v"),
        ("a", "v\r\nprivate: x"),
        ("a", "v\0"),
        ("a", "\u{7f}"),
    ] {
        reject(head(&[TYPE, bad]), Failure::Http(Rejection::Headers));
    }
    let mut fields = vec![("x", "v"); MAX_FIELDS];
    fields[0] = TYPE;
    assert!(replay_head(&fields));
    fields.push(("x", "v"));
    reject(head(&fields), Failure::Http(Rejection::Headers));
    let large = "v".repeat(MAX_FIELD_BYTES - 1);
    let full = ("x", large.as_str());
    assert!(replay_head(&[TYPE, full]));
    reject(
        head(&[TYPE, ("xx", &large)]),
        Failure::Http(Rejection::Headers),
    );
    // HTTP/2 charges :status too and requires a list strictly below the ceiling.
    let rest =
        MAX_HEADER_BYTES - 43 - 5 * 32 - TYPE.0.len() - TYPE.1.len() - 3 * MAX_FIELD_BYTES - 1;
    let last = "x".repeat(rest);
    let fields = [TYPE, full, full, full, ("x", &last)];
    assert!(replay_head(&fields));
    reject(
        head(&[TYPE, full, full, full, ("xx", &last)]),
        Failure::Http(Rejection::Headers),
    );
    // HTTP/1.1 retains its inclusive ordinary-field limit.
    let length = ("Content-Length", "0");
    for extra in [43, 44] {
        let last = "x".repeat(rest + extra - 32 - length.0.len() - length.1.len());
        let fields = [TYPE, length, full, full, full, ("x", &last)];
        let replay = replay();
        let result = replay.input.begin(Head {
            protocol: Protocol::Http11,
            ..head(&fields)
        });
        assert_eq!(
            result.err(),
            (extra > 43).then_some(Failure::Http(Rejection::Headers))
        );
    }
    for n in [
        (rustide_editor::agent::responses::framing::MAX_STREAM_BYTES + 1).to_string(),
        "9".repeat(4000),
    ] {
        reject(head(&[TYPE, ("content-length", &n)]), Failure::SizeLimit);
    }
}

fn replay_head(fields: &[(&str, &str)]) -> bool {
    let replay = replay();
    replay.input.begin(head(fields)).is_ok()
}

fn data() -> Vec<u8> {
    envelopes::wire(&envelopes::records())
        .replace("\r\n", "\n")
        .into_bytes()
}

fn drain(stream: &mut Stream, base: &Snapshot) {
    for _ in 0..32 {
        match stream.poll(base).unwrap() {
            DeliveryStep::Event(Event::Receiving | Event::Ignored) => {}
            DeliveryStep::Waiting => return,
            _ => panic!("unexpected terminal event"),
        }
    }
    panic!("no idle turn")
}

#[test]
fn only_matching_clean_completion_promotes_the_candidate() {
    use http::{End, Flow};
    let bytes = data();
    let length = bytes.len().to_string();
    let ty = ("cOnTenT-TypE", " TEXT/Event-Stream ; CHARSET=\"UTF-8\"\t");
    let fixed = [ty, ("content-length", &length)];
    let streamed = [TYPE, ("Transfer-Encoding", "CHUNKED")];
    for response in [
        Head {
            protocol: Protocol::Http11,
            ..head(&fixed)
        },
        Head {
            protocol: Protocol::Http11,
            ..head(&streamed)
        },
        head(&fixed),
        head(&[TYPE]),
    ] {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut body = input.begin(response).unwrap();
        let mut fake = b"invalid".as_slice();
        assert!(
            stream
                .receive_bytes(&base, stream.turn(), Some(&mut fake))
                .is_err()
        );
        assert_eq!(fake, b"invalid");
        assert_eq!(body.write(&bytes).unwrap(), Flow::Ready);
        drain(&mut stream, &base);
        assert_eq!(stream.meter().output_tokens, Some(12));
        assert!(stream.preview().is_none());
        assert_eq!(closed.load(Ordering::Acquire), 0);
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
fn a_full_queue_retains_a_chunk_and_rejects_overwrite_or_premature_finish() {
    use http::{End, Flow};
    for misuse in 0..3 {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut body = input.begin(head(&[TYPE])).unwrap();
        let bytes = data();
        for byte in &bytes[..3] {
            assert_eq!(body.write(&[*byte]), Ok(Flow::Ready));
        }
        assert_eq!(body.write(&bytes[3..]), Ok(Flow::Backpressured));
        assert_eq!(body.flush(), Ok(Flow::Backpressured));
        let failed = Failure::Http(Rejection::Backpressure);
        match misuse {
            0 => {
                assert_eq!(
                    stream.poll(&base),
                    Ok(DeliveryStep::Event(Event::Receiving))
                );
                assert_eq!(body.flush(), Ok(Flow::Ready));
                body.finish(End::Complete).unwrap();
            }
            1 => {
                assert_eq!(body.write(b"more"), Err(failed));
                assert_eq!(body.finish(End::Complete), Err(Failure::NotRunning));
            }
            _ => assert_eq!(body.finish(End::Complete), Err(failed)),
        }
        assert_eq!(closed.load(Ordering::Acquire), 1);
        for _ in 0..32 {
            if stream.state() != State::Running {
                break;
            }
            match stream.poll(&base) {
                Ok(DeliveryStep::Event(_)) => {}
                Err(reason) => assert_eq!(reason, failed),
                _ => panic!(),
            }
        }
        if misuse == 0 {
            assert_eq!(stream.state(), State::Reviewing);
            assert_eq!(stream.preview().unwrap().after, "service_healthy");
        } else {
            assert_eq!(stream.state(), State::Failed(failed));
            assert!(stream.preview().is_none());
        }
    }
}

#[test]
fn a_complete_event_cannot_mask_loss_truncation_trailers_or_extra_input() {
    use http::{End, Flow};
    let bytes = data();
    let more = (bytes.len() + 1).to_string();
    for case in 0..5 {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            ..
        } = replay();
        let mut body = input
            .begin(head(&[TYPE, ("content-length", &more)]))
            .unwrap();
        assert_eq!(body.write(&bytes).unwrap(), Flow::Ready);
        drain(&mut stream, &base);
        assert_eq!(stream.meter().input_tokens, Some(50));
        let expected = if case >= 3 {
            Failure::Http(Rejection::Framing)
        } else {
            Failure::Interrupted
        };
        match case {
            0 => drop(body),
            1 => assert_eq!(body.finish(End::Complete), Err(expected)),
            2 => assert_eq!(body.finish(End::Interrupted), Err(expected)),
            3 => assert_eq!(body.finish(End::Trailers), Err(expected)),
            _ => assert_eq!(body.write(b"xx"), Err(expected)),
        }
        assert_eq!(stream.poll(&base), Err(expected));
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert_eq!(stream.meter().input_tokens, Some(50));
        assert!(stream.preview().is_none());
    }
}

#[test]
fn cancel_idle_expiry_and_drop_stop_a_pending_response_once() {
    use rustide_editor::agent::responses::transport::IDLE_LIMIT;
    for case in 0..4 {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            closed,
            elapsed,
        } = replay();
        match case {
            0 => stream.cancel(),
            1 => {
                elapsed.store(IDLE_LIMIT.as_secs(), Ordering::Release);
                assert_eq!(stream.tick(&base), Err(Failure::Interrupted));
            }
            2 => drop(stream),
            _ => {
                elapsed.store(Limits::default().elapsed.as_secs(), Ordering::Release);
                assert_eq!(stream.tick(&base), Ok(State::Paused(Pause::TimeLimit)));
            }
        }
        assert_eq!(closed.load(Ordering::Acquire), 1);
        assert_eq!(input.begin(head(&[TYPE])).err(), Some(Failure::NotRunning));
        assert_eq!(closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn the_selected_lower_header_ceiling_survives_the_handoff() {
    let limit = TYPE.0.len() + TYPE.1.len() + 32 + 42 + 1;
    for header_limit in [1, 42, limit - 1, limit] {
        let replay = configured(Settings {
            header_limit,
            ..Settings::STRICT
        });
        let result = replay.input.begin(head(&[TYPE]));
        if header_limit == limit {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.err(), Some(Failure::Http(Rejection::Headers)));
        }
    }
}

#[test]
fn both_declared_and_unannounced_bodies_stop_at_the_stream_limit() {
    use http::{End, Flow};
    use rustide_editor::agent::responses::{framing::MAX_STREAM_BYTES, transport::CHUNK_BYTES};
    let bytes = data();
    let length = MAX_STREAM_BYTES.to_string();
    let fixed = [TYPE, ("content-length", length.as_str())];
    for declared in [true, false] {
        let Replay {
            _host,
            base,
            mut stream,
            input,
            ..
        } = replay();
        let mut body = input
            .begin(if declared {
                head(&fixed)
            } else {
                head(&[TYPE])
            })
            .unwrap();
        drain(&mut stream, &base);
        let mut left = MAX_STREAM_BYTES - bytes.len();
        let mut padding = vec![b':'; CHUNK_BYTES];
        while left > 0 {
            let len = left.min(CHUNK_BYTES);
            padding[len - 1] = b'\n';
            assert_eq!(body.write(&padding[..len]), Ok(Flow::Ready));
            left -= len;
            drain(&mut stream, &base);
        }
        assert_eq!(body.write(&bytes), Ok(Flow::Ready));
        drain(&mut stream, &base);
        assert!(stream.preview().is_none());
        if declared {
            body.finish(End::Complete).unwrap();
            assert!(matches!(
                stream.poll(&base),
                Ok(DeliveryStep::Event(Event::Reviewing(_)))
            ));
        } else {
            assert_eq!(body.write(b"x"), Err(Failure::SizeLimit));
            assert_eq!(stream.poll(&base), Err(Failure::SizeLimit));
            assert!(stream.preview().is_none());
        }
    }
    let replay = replay();
    let mut body = replay.input.begin(head(&[TYPE])).unwrap();
    assert_eq!(
        body.write(&vec![0; CHUNK_BYTES + 1]),
        Err(Failure::SizeLimit)
    );
    assert_eq!(body.write(b"x"), Err(Failure::NotRunning));
}
