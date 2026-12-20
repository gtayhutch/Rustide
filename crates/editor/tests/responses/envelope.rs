use super::envelopes::{records, wire};
use super::{Document, Event, Failure, Host, MODEL, State, Stream, TEXT, prepare};
use rustide_editor::agent::responses::{Decoder, JsonDecoder, framing};

fn replay(input: &str) -> Result<Stream, Failure> {
    let doc = Document::new(TEXT);
    let base = doc.snapshot();
    let host = Host::default();
    let mut stream = prepare(&base, &host)
        .with_decoder(Box::<JsonDecoder>::default())
        .confirm(&base, 13..28)
        .unwrap();
    let turn = stream.turn();
    let result = (|| {
        let mut bytes = input.as_bytes();
        while !bytes.is_empty() {
            let before = bytes.len();
            stream.receive_bytes(&base, turn, Some(&mut bytes))?;
            assert!(bytes.len() < before);
            assert!(stream.preview().is_none());
        }
        stream.receive_bytes(&base, turn, None)
    })();
    let log = host.log.lock().unwrap();
    assert_eq!((log.sends, log.closes), (1, 1));
    assert_eq!(doc.text(), TEXT);
    match result {
        Ok(Event::Reviewing(_)) => Ok(stream),
        Ok(_) => panic!("unexpected terminal event"),
        Err(reason) => {
            assert!(stream.preview().is_none());
            assert_eq!(stream.state(), State::Failed(reason));
            assert!(stream.receive_bytes(&base, turn, None).is_err());
            Err(reason)
        }
    }
}

fn change(index: usize, from: &str, to: &str) -> String {
    let mut list = records();
    assert!(list[index].contains(from));
    list[index] = list[index].replacen(from, to, 1);
    wire(&list)
}

fn invalid(input: &str) {
    assert!(matches!(replay(input), Err(Failure::UnexpectedFrame)));
}

#[test]
fn both_sequence_origins_and_optional_progress_preserve_usage() {
    let mut list = records();
    let stream = replay(&wire(&list)).unwrap();
    let meter = stream.meter();
    assert_eq!(meter.input_tokens, Some(50));
    assert_eq!(meter.output_tokens, Some(12));
    assert_eq!(meter.cached_tokens, Some(4));
    assert_eq!(stream.preview().unwrap().after, "service_healthy");

    list.remove(1);
    list[0] = list[0].replace("number\":0", "number\":1");
    let named = format!("event: response.created\n{}", wire(&list))
        .replace("service_healthy", r"good\uD83C\uDF31")
        .replace("item_id", r"item\u005fid")
        .replace(
            r#""type":"response."#,
            r#""response_id":"resp_fixture","type":"response."#,
        );
    assert_eq!(replay(&named).unwrap().preview().unwrap().after, "good🌱");
}

#[test]
fn duplicate_or_malformed_keys_fail_at_any_level() {
    for (index, from, to) in [
        (0, r#""type":"#, r#""type":0,"type":"#),
        (0, r#""id":"#, r#""\u0069d":"resp_fixture","id":"#),
        (
            1,
            r#""output":"#,
            r#""metadata":{"nested":[{"x":1,"\u0078":2}]},"output":"#,
        ),
        (2, r#""role":"#, r#""role":"assistant","role":"#),
        (4, r#""delta":"#, r#""de\u006cta":"bad","delta":"#),
        (6, r#""text":"#, r#""text":"bad","text":"#),
        (8, r#""text":"#, r#""text":"bad","text":"#),
        (
            9,
            r#""cached_tokens":"#,
            r#""cached_tokens":4,"cached_tokens":"#,
        ),
        (9, r#""usage":"#, r#""usage":null,"usage":"#),
        (
            9,
            r#""usage":"#,
            r#""metadata":{"unrelated":"\ud800"},"usage":"#,
        ),
    ] {
        invalid(&change(index, from, to));
    }
    invalid(&change(0, "}}", "}}{}"));
    invalid(&change(0, "}}", "},}"));
}

#[test]
fn response_item_indices_model_and_body_must_stay_bound() {
    for idx in [0, 1, 9] {
        invalid(&change(idx, MODEL, "another"));
        invalid(&change(idx, "resp_fixture", "resp_other"));
        invalid(&change(idx, "resp_fixture", ""));
        invalid(&change(idx, "resp_fixture", &"r".repeat(129)));
        invalid(&change(idx, r#""store":false"#, r#""store":true"#));
        invalid(&change(idx, r#""error":null"#, r#""error":{}"#));
    }
    for idx in 2..=9 {
        invalid(&change(idx, "msg_fixture", "msg_other"));
    }
    for idx in 2..=8 {
        invalid(&change(idx, r#""output_index":0"#, r#""output_index":1"#));
    }
    for idx in 3..=7 {
        invalid(&change(
            idx,
            r#""content_index":0"#,
            r#""content_index":-0"#,
        ));
    }
    for idx in 0..=9 {
        invalid(&change(idx, "{", r#"{"response_id":"wrong","#));
    }
    for idx in 5..=9 {
        invalid(&change(idx, "service_healthy", "different"));
    }
    invalid(&change(3, "msg_fixture", "msg with spaces"));
    invalid(&change(0, "resp_fixture", "msg_fixture"));
    invalid(&change(4, r#""xy""#, &format!("\"{}\"", "x".repeat(257))));
}

#[test]
fn dropped_repeated_and_reordered_events_never_reach_review() {
    for index in 0..10 {
        let mut list = records();
        list.remove(index);
        assert!(replay(&wire(&list)).is_err());
        let mut list = records();
        list.insert(index, list[index].clone());
        invalid(&wire(&list));
        let mut list = records();
        list.swap(index, (index + 1) % 10);
        invalid(&wire(&list));
    }
    invalid(&format!("event: response.completed\n{}", wire(&records())));
    invalid(&change(4, "output_text.delta", "output_text.done"));
    invalid(&change(0, "response.created", "response.in_progress"));
    invalid(&change(
        4,
        "output_text.delta",
        "function_call_arguments.delta",
    ));
    invalid(&change(8, "output_item.done", "output_item.added"));
    invalid(&change(
        2,
        r#""sequence_number":2"#,
        r#""sequence_number":2.0"#,
    ));
    invalid(&change(
        0,
        r#""sequence_number":0"#,
        r#""sequence_number":2"#,
    ));
    invalid(&change(
        5,
        r#""sequence_number":5"#,
        r#""sequence_number":18446744073709551616"#,
    ));
}

#[test]
fn tools_nonfinal_messages_and_extra_parts_are_rejected() {
    for idx in [2, 8, 9] {
        invalid(&change(idx, "assistant", "user"));
        invalid(&change(idx, "message", "function_call"));
        invalid(&change(
            idx,
            r#""role":"#,
            r#""phase":"commentary","role":"#,
        ));
    }
    invalid(&change(0, r#""tools":[]"#, r#""tools":[{}]"#));
    invalid(&change(1, r#""output":[]"#, r#""output":[{}]"#));
    invalid(&change(2, r#""content":[]"#, r#""content":[{}]"#));
    invalid(&change(3, r#""text":"""#, r#""text":"extra""#));
    invalid(&change(4, r#""logprobs":[]"#, r#""logprobs":[{}]"#));
    invalid(&change(7, r#""annotations":[]"#, r#""annotations":[{}]"#));
    invalid(&change(8, r#""content":["#, r#""content":[{},"#));
    invalid(&change(9, r#""output":["#, r#""output":[{},"#));
    invalid(&change(
        9,
        r#""status":"completed""#,
        r#""status":"incomplete""#,
    ));
    invalid(&change(
        9,
        r#""status":"completed","content""#,
        r#""status":"in_progress","content""#,
    ));
    invalid(&change(
        9,
        r#""incomplete_details":null"#,
        r#""incomplete_details":{}"#,
    ));
}

#[test]
fn cache_reads_and_writes_cannot_count_the_same_input_twice() {
    let counts = |written| {
        change(
            9,
            r#""cached_tokens":4"#,
            &format!(r#""cached_tokens":4,"cache_write_tokens":{written}"#),
        )
    };
    assert_eq!(replay(&counts(46)).unwrap().meter().cached_tokens, Some(4));
    invalid(&counts(47));
}

#[test]
fn a_complete_looking_prefix_needs_a_clean_stream_end() {
    let list = records();
    for end in 0..list.len() {
        assert!(matches!(
            replay(&wire(&list[..end])),
            Err(Failure::Interrupted)
        ));
    }
    let full = wire(&list);
    assert!(matches!(replay(full.trim_end()), Err(Failure::Interrupted)));
    invalid(&(full + "data: [DONE]\n\n"));
}

#[test]
fn usage_requires_integers_with_consistent_totals_and_details() {
    for (from, to) in [
        ("input_tokens\":50", "input_tokens\":0"),
        ("input_tokens\":50", "input_tokens\":50e0"),
        ("output_tokens\":12", "output_tokens\":4097"),
        ("total_tokens\":62", "total_tokens\":61"),
        ("cached_tokens\":4", "cached_tokens\":51"),
        ("cached_tokens\":4", "cache_write_tokens\":51"),
        ("reasoning_tokens\":2", "reasoning_tokens\":13"),
        ("reasoning_tokens\":2", "reasoning_tokens\":null"),
        ("total_tokens", "other_tokens"),
    ] {
        invalid(&change(9, from, to));
    }
}

#[test]
fn failures_and_refusal_never_yield_a_partial_edit() {
    let mut list = records();
    list[3] = list[3].replace("output_text", "refusal");
    assert!(matches!(replay(&wire(&list)), Err(Failure::Refused)));
    for (kind, reason) in [
        ("failed", Failure::Interrupted),
        ("incomplete", Failure::Incomplete),
    ] {
        let mut list = records();
        list[5] = list[1]
            .replace("in_progress", kind)
            .replace("number\":1", "number\":5");
        assert!(matches!(replay(&wire(&list)), Err(error) if error == reason));
        list[5] = list[5].replace("resp_fixture", "other");
        invalid(&wire(&list));
    }
    let error = "data: {\"type\":\"error\",\"sequence_number\":1,\"message\":\"opaque\"}\n\n";
    assert!(matches!(replay(error), Err(Failure::Interrupted)));
}

#[test]
fn decoder_cannot_resume_after_a_bad_or_terminal_record() {
    for valid in [false, true] {
        let mut decoder = JsonDecoder::default();
        let list = records();
        let event = |i: usize| framing::Event {
            name: None,
            data: &list[i],
        };
        if valid {
            for i in 0..10 {
                assert!(decoder.decode(event(i)).is_ok());
            }
        } else {
            assert!(decoder.decode(event(3)).is_err());
        }
        assert!(decoder.decode(event(0)).is_err());
    }
}
