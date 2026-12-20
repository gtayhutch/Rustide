//! Synthetic, single-message Responses exchange. No recorded provider data.
use rustide_editor::agent::responses::MODEL;

pub fn records() -> Vec<String> {
    let response = format!(
        r#""object":"response","model":"{MODEL}","id":"resp_fixture","error":null,"incomplete_details":null,"store":false,"tools":[]"#
    );
    let open =
        format!(r#""response":{{{response},"status":"in_progress","output":[],"usage":null}}"#);
    let message = r#""type":"message","role":"assistant","id":"msg_fixture""#;
    let location = r#""output_index":0,"content_index":0,"item_id":"msg_fixture""#;
    let text = r#""{\"replacement\":\"service_healthy\"}""#;
    let part = format!(r#"{{"type":"output_text","text":{text},"annotations":[],"logprobs":[]}}"#);
    let item = format!(r#"{{{message},"status":"completed","content":[{part}]}}"#);
    let usage = r#"{"input_tokens":50,"input_tokens_details":{"cached_tokens":4},"output_tokens":12,"output_tokens_details":{"reasoning_tokens":2},"total_tokens":62}"#;
    [
        ("created", open.clone()),
        ("in_progress", open),
        ("output_item.added", format!(r#""output_index":0,"item":{{{message},"status":"in_progress","content":[]}}"#)),
        ("content_part.added", format!(r#"{location},"part":{{"type":"output_text","text":"","annotations":[]}}"#)),
        ("output_text.delta", format!(r#"{location},"delta":"{{\"replacement\":\"","logprobs":[],"obfuscation":"xy""#)),
        ("output_text.delta", format!(r#"{location},"delta":"service_healthy\"}}""#)),
        ("output_text.done", format!(r#"{location},"text":{text}"#)),
        ("content_part.done", format!(r#"{location},"part":{part}"#)),
        ("output_item.done", format!(r#""output_index":0,"item":{item}"#)),
        ("completed", format!(r#""response":{{{response},"status":"completed","output":[{item}],"usage":{usage}}}"#)),
    ]
    .into_iter().enumerate()
    .map(|(seq, (kind, body))| format!(r#"{{"type":"response.{kind}","sequence_number":{seq},{body}}}"#))
    .collect()
}

pub fn wire(records: &[String]) -> String {
    records
        .iter()
        .map(|event| format!("data: {event}\r\n\r\n"))
        .collect()
}
