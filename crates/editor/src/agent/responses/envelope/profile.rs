//! Shape checks for the foreground, tool-free request encoded by payload.
use super::super::{MAX_INPUT_TOKENS, MAX_OUTPUT_TOKENS, MODEL, Packet};
use super::{Object, Value, check, empty, label};

pub(super) fn identity(fields: &mut Object) -> Option<String> {
    let id = fields.remove("id")?.text()?;
    check(
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
    )?;
    Some(id)
}

pub(super) fn response(fields: &mut Object, status: &str) -> Option<()> {
    label(fields, "object", "response")?;
    label(fields, "model", MODEL)?;
    label(fields, "status", status)?;
    if matches!(status, "failed" | "incomplete") {
        // These states can only end the run without a proposal.
        return Some(());
    }
    for key in [
        "error",
        "incomplete_details",
        "previous_response_id",
        "conversation",
    ] {
        check(matches!(fields.remove(key), None | Some(Value::Null)))?;
    }
    for key in ["background", "store"] {
        check(matches!(
            fields.remove(key),
            None | Some(Value::Bool(false))
        ))?;
    }
    empty(fields.remove("tools"))?;
    if let Some(limit) = fields.remove("max_output_tokens") {
        check(limit.uint()? == MAX_OUTPUT_TOKENS)?;
    }
    if status == "in_progress" {
        empty(Some(fields.remove("output")?))?;
        check(matches!(fields.remove("usage"), None | Some(Value::Null)))?;
    }
    // Known response metadata is inert. It went through the same bounded
    // parse and duplicate checks, even when nested in an unused field.
    check(fields.keys().all(|key| {
        matches!(
            key.as_str(),
            "output"
                | "usage"
                | "metadata"
                | "created_at"
                | "completed_at"
                | "instructions"
                | "input"
                | "temperature"
                | "top_p"
                | "top_logprobs"
                | "reasoning"
                | "reasoning_effort"
                | "max_tool_calls"
                | "parallel_tool_calls"
                | "text"
                | "tool_choice"
                | "truncation"
                | "user"
                | "service_tier"
                | "safety_identifier"
                | "prompt_cache_key"
                | "prompt_cache_retention"
                | "access_programs"
                | "billing"
                | "frequency_penalty"
                | "presence_penalty"
        )
    }))
}

pub(super) fn message(mut item: Object, text: Option<&str>) -> Option<()> {
    label(&mut item, "type", "message")?;
    label(&mut item, "role", "assistant")?;
    check(match item.remove("phase") {
        None | Some(Value::Null) => true,
        Some(Value::Text(phase)) => phase == "final_answer",
        _ => false,
    })?;
    let content = item.remove("content")?;
    match text {
        None => {
            label(&mut item, "status", "in_progress")?;
            empty(Some(content))?;
        }
        Some(expected) => {
            label(&mut item, "status", "completed")?;
            output_text(content.one()?, expected)?;
        }
    }
    check(item.is_empty())
}

pub(super) fn output_text(mut part: Object, expected: &str) -> Option<()> {
    label(&mut part, "type", "output_text")?;
    label(&mut part, "text", expected)?;
    empty(part.remove("annotations"))?;
    empty(part.remove("logprobs"))?;
    check(part.is_empty())
}

pub(super) fn usage(mut fields: Object, text: &str) -> Option<Packet<'_>> {
    let input = fields.remove("input_tokens")?.uint()?;
    let output = fields.remove("output_tokens")?.uint()?;
    check((1..=MAX_INPUT_TOKENS).contains(&input) && (1..=MAX_OUTPUT_TOKENS).contains(&output))?;
    check(fields.remove("total_tokens")?.uint()? == input + output)?;
    let mut cached_tokens = None;
    if let Some(value) = fields.remove("input_tokens_details") {
        let mut details = value.object()?;
        if let Some(cached) = details.remove("cached_tokens") {
            let count = cached.uint()?;
            check(count <= input)?;
            cached_tokens = Some(count);
        }
        if let Some(written) = details.remove("cache_write_tokens") {
            // Cache reads and cache writes are disjoint input categories.
            check(written.uint()? <= input - cached_tokens.unwrap_or(0))?;
        }
        check(details.is_empty())?;
    }
    if let Some(value) = fields.remove("output_tokens_details") {
        let mut details = value.object()?;
        if let Some(tokens) = details.remove("reasoning_tokens") {
            check(tokens.uint()? <= output)?;
        }
        check(details.is_empty())?;
    }
    check(fields.is_empty())?;
    Some(Packet::Completed {
        text,
        input_tokens: input,
        output_tokens: output,
        cached_tokens,
    })
}
