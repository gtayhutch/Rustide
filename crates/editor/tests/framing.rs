#![forbid(unsafe_code)]

use rustide_editor::agent::responses::framing::{
    Error, Framer, MAX_DATA_BYTES, MAX_FIELDS, MAX_LINE_BYTES, MAX_LINES, MAX_NAME_BYTES,
    MAX_RECORDS, MAX_STEP_BYTES, MAX_STREAM_BYTES,
};

fn drain(framer: &mut Framer, mut bytes: &[u8]) -> Result<usize, Error> {
    let mut count = 0;
    while !bytes.is_empty() {
        let before = bytes.len();
        count += usize::from(framer.next(&mut bytes)?.is_some());
        assert!((1..=MAX_STEP_BYTES).contains(&(before - bytes.len())));
    }
    Ok(count)
}

fn parse(bytes: &[u8]) -> Result<usize, Error> {
    let mut framer = Framer::default();
    let count = drain(&mut framer, bytes)?;
    framer.finish()?;
    Ok(count)
}

#[test]
fn a_record_split_inside_bom_crlf_and_utf8_is_delivered_once() {
    let input = "\u{feff}: keepalive\r\nevent: response.output_text.delta\r\ndata: {\r\ndata:  \"text\":\"🧭\"}\r\n\r\n";
    let mut framer = Framer::default();
    let mut count = 0;
    for byte in input.as_bytes().chunks(1) {
        let mut chunk = byte;
        if let Some(event) = framer.next(&mut chunk).unwrap() {
            assert!(event.name == Some("response.output_text.delta"));
            assert!(event.data == "{\n \"text\":\"🧭\"}");
            count += 1;
        }
        assert!(chunk.is_empty());
    }
    assert_eq!(count, 1);
    framer.finish().unwrap();
}

#[test]
fn all_two_chunk_splits_preserve_values_and_reset_per_record_fields() {
    let input = "\u{feff}\r\n:ping\r\nevent: response.text_1-done\rdata:  café:1\n:ping\ndata\r\ndata:\t世界\r\n\r\ndata:\n\n:trailer\n";
    for i in 0..=input.len() {
        let mut framer = Framer::default();
        let (left, right) = input.as_bytes().split_at(i);
        let mut expected = [
            (Some("response.text_1-done"), " café:1\n\n\t世界"),
            (None, ""),
        ]
        .into_iter();
        for mut bytes in [left, right] {
            while !bytes.is_empty() {
                if let Some(event) = framer.next(&mut bytes).unwrap() {
                    assert!(Some((event.name, event.data)) == expected.next());
                }
            }
        }
        assert!(expected.next().is_none());
        framer.finish().unwrap();
    }
    assert_eq!(parse(b"data:x\r\rdata:y\r\r"), Ok(2));
}

#[test]
fn a_pull_has_bounded_work_and_never_queues_the_next_record() {
    let mut framer = Framer::default();
    let mut wire = vec![b' '; MAX_STEP_BYTES];
    wire[0] = b':';
    wire.extend_from_slice(b"\ndata:x\n\ndata:y\n\n");
    let mut bytes = wire.as_slice();
    assert!(framer.next(&mut bytes).unwrap().is_none());
    assert_eq!(wire.len() - bytes.len(), MAX_STEP_BYTES);
    assert!(framer.next(&mut bytes).unwrap().unwrap().data == "x");
    assert!(bytes == b"data:y\n\n");
    assert!(framer.next(&mut &[][..]).unwrap().is_none());
    assert_eq!(framer.finish(), Err(Error::Incomplete));
    assert_eq!(parse(&wire), Ok(2));
}

#[test]
fn malformed_fields_and_encodings_fail_closed_even_after_complete_data() {
    let invalid: &[(&[u8], Error)] = &[
        (b"retry:1\n", Error::InvalidField),
        (b"id:private\n", Error::InvalidField),
        (b"Data:x\n", Error::InvalidField),
        (b"data :x\n", Error::InvalidField),
        (b"unknown:private\n", Error::InvalidField),
        (b"event\n", Error::InvalidField),
        (b"event: response text\n", Error::InvalidField),
        (b"event:x\nevent:x\n", Error::InvalidField),
        (b"event:x\n\n", Error::MissingData),
        (b"data:\x7f", Error::InvalidControl),
        (b":\x00", Error::InvalidControl),
        (b":\xff\n", Error::InvalidUtf8),
        (b"data:\xc0\x80\n", Error::InvalidUtf8),
        (b"data:\xe2\r", Error::InvalidUtf8),
        (b"\xef\xbb\xbfdata:x\n", Error::InvalidField),
    ];
    for &(bytes, error) in invalid {
        let mut framer = Framer::default();
        assert_eq!(drain(&mut framer, b"data:x\n\n"), Ok(1));
        assert_eq!(drain(&mut framer, bytes), Err(error));
        assert!(!format!("{error:?} {error}").contains("private"));
        framer.cancel();
        assert_stopped(&mut framer, error);
    }
    assert_eq!(
        parse(b"\xef\xbb\xbf\xef\xbb\xbfdata:x\n\n"),
        Err(Error::InvalidField)
    );
}

fn assert_stopped(framer: &mut Framer, error: Error) {
    let mut later = b"data:late\n\n".as_slice();
    let before = later.len();
    assert_eq!(framer.next(&mut later).err(), Some(error));
    assert_eq!(later.len(), before);
    assert_eq!(framer.finish(), Err(error));
}

#[test]
fn eof_never_synthesizes_a_blank_line_or_authorizes_a_terminal_event() {
    for bytes in [
        b"".as_slice(),
        b"\r\n\n",
        b":ping\n\n",
        b"data:x",
        b"data:x\n",
        b"data:x\n\nevent:x\n",
        b"data:x\n\n:",
        b"data:x\n\ndata:\xc2",
    ] {
        assert_eq!(parse(bytes), Err(Error::Incomplete));
    }
    let mut framer = Framer::default();
    // Only framing. A separate decoder must reject non-JSON and false completion.
    assert_eq!(
        drain(&mut framer, b"event:response.completed\ndata:[DONE]\n\n"),
        Ok(1)
    );
    framer.finish().unwrap();
    framer.cancel();
    assert_stopped(&mut framer, Error::Finished);
}

#[test]
fn cancellation_drops_partial_input_and_refuses_late_bytes() {
    for bytes in [
        b"".as_slice(),
        b"data:x\n\ndata:y\n",
        b"data:\xc2",
        b"data:x\r\r",
    ] {
        let mut framer = Framer::default();
        drain(&mut framer, bytes).unwrap();
        framer.cancel();
        framer.cancel();
        assert_stopped(&mut framer, Error::Cancelled);
    }
}

#[test]
fn budget_charges_real_bytes_even_for_comments_and_split_crlf() {
    let mut stream = b"data:x\r\n\r\n".to_vec();
    let comment = format!(":{}\n", "a".repeat(MAX_LINE_BYTES - 2));
    while MAX_STREAM_BYTES - stream.len() >= comment.len() {
        stream.extend_from_slice(comment.as_bytes());
    }
    stream.push(b':');
    stream.resize(MAX_STREAM_BYTES - 1, b' ');
    stream.push(b'\n');
    assert_eq!(parse(&stream), Ok(1));
    stream.push(b'\n');
    assert_eq!(parse(&stream), Err(Error::StreamLimit));
    let mut lines = b"data:x\n\n".to_vec();
    lines.extend_from_slice(&b":\r\n".repeat(MAX_LINES - 2));
    assert_eq!(parse(&lines), Ok(1));
    lines.push(b'\n');
    assert_eq!(parse(&lines), Err(Error::LineCount));
}

#[test]
fn each_buffer_has_an_independent_inclusive_limit() {
    let line = format!(":{}\ndata:x\n\n", "s".repeat(MAX_LINE_BYTES - 1));
    assert_eq!(parse(line.as_bytes()), Ok(1));
    assert_eq!(parse(format!(":{line}").as_bytes()), Err(Error::LineLimit));
    let name = "x".repeat(MAX_NAME_BYTES);
    assert_eq!(parse(format!("event:{name}\ndata\n\n").as_bytes()), Ok(1));
    assert_eq!(
        parse(format!("event:{name}x\ndata\n\n").as_bytes()),
        Err(Error::NameLimit)
    );
    let half = "a".repeat(MAX_DATA_BYTES / 2);
    let payload = format!("data:{half}\ndata:{}", &half[1..]);
    assert_eq!(parse(format!("{payload}\n\n").as_bytes()), Ok(1));
    assert_eq!(
        parse(format!("{payload}a\n\n").as_bytes()),
        Err(Error::DataLimit)
    );
}

#[test]
fn field_and_record_limits_count_empty_data_and_the_event_name() {
    let fields = format!("event:x\n{}", "data\n".repeat(MAX_FIELDS - 1));
    assert_eq!(parse(format!("{fields}\n").as_bytes()), Ok(1));
    assert_eq!(
        parse(format!("{fields}data\n\n").as_bytes()),
        Err(Error::FieldLimit)
    );
    let mut records = b"data\n\n".repeat(MAX_RECORDS);
    assert_eq!(parse(&records), Ok(MAX_RECORDS));
    records.extend_from_slice(b"data\n\n");
    assert_eq!(parse(&records), Err(Error::RecordLimit));
}
