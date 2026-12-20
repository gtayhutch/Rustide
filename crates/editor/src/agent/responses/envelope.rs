//! Single-response, single-assistant-message subset of Responses events.
//! A validated packet still has to pass the stream, budget and review gates.
mod json;
mod profile;

use super::{Decoder, Failure, MAX_OUTPUT_BYTES, Packet, framing};
use json::{Object, Value};
use profile::{identity, message, output_text, response, usage};

#[derive(Default)]
enum Stage {
    #[default]
    Start,
    Created,
    Progress,
    Message,
    Content,
    Deltas,
    TextDone,
    PartDone,
    ItemDone,
    Closed,
}

/// Create a fresh decoder for each explicitly authorized, framed request.
/// Accepts only a consecutive stream starting at zero or one. IDs and
/// generated text are private and never used as error messages.
#[derive(Default)]
pub struct JsonDecoder {
    stage: Stage,
    next: Option<u64>,
    response: String,
    item: String,
    text: String,
}

impl Decoder for JsonDecoder {
    fn decode<'a>(&'a mut self, event: framing::Event<'a>) -> Result<Option<Packet<'a>>, Failure> {
        match self.step(event).ok_or(Failure::UnexpectedFrame)? {
            Signal::Metadata => Ok(None),
            Signal::Packet(packet) => Ok(Some(packet)),
        }
    }
}

enum Signal<'a> {
    Metadata,
    Packet(Packet<'a>),
}

fn check(valid: bool) -> Option<()> {
    valid.then_some(())
}

fn label(fields: &mut Object, key: &str, expected: &str) -> Option<()> {
    check(fields.remove(key)?.text()? == expected)
}

fn index(fields: &mut Object, key: &str) -> Option<()> {
    check(fields.remove(key)?.uint()? == 0)
}

fn empty(value: Option<Value>) -> Option<()> {
    match value {
        None => Some(()),
        Some(Value::Array(items)) if items.is_empty() => Some(()),
        _ => None,
    }
}

impl JsonDecoder {
    fn step(&mut self, event: framing::Event<'_>) -> Option<Signal<'_>> {
        use Stage::*;
        // All early failures are terminal, including in standalone use.
        let stage = std::mem::replace(&mut self.stage, Closed);
        check(!matches!(stage, Closed))?;
        let mut fields = json::parse(event.data)?;
        let kind = fields.remove("type")?.text()?;
        check(event.name.is_none_or(|name| name == kind))?;
        let seq = fields.remove("sequence_number")?.uint()?;
        check(self.next.map_or(seq <= 1, |next| seq == next))?;
        self.next = Some(seq.checked_add(1)?);
        let explicit_id = fields.remove("response_id");
        if matches!(stage, Start) && kind == "response.created" {
            let mut data = fields.remove("response")?.object()?;
            self.response = identity(&mut data)?;
            response(&mut data, "in_progress")?;
            if let Some(id) = explicit_id {
                check(id.text()? == self.response)?;
            }
            check(fields.is_empty())?;
            self.stage = Created;
            return Some(Signal::Metadata);
        }
        if let Some(id) = explicit_id {
            check(!self.response.is_empty() && id.text()? == self.response)?;
        }
        if kind == "error" {
            // Never forward remote error text, hints or retry instructions.
            return Some(Signal::Packet(Packet::Failed));
        }
        check(!matches!(stage, Start))?;
        if matches!(kind.as_str(), "response.failed" | "response.incomplete") {
            let mut data = self.bound_response(&mut fields)?;
            let status = kind.strip_prefix("response.")?;
            response(&mut data, status)?;
            return Some(Signal::Packet(if status == "failed" {
                Packet::Failed
            } else {
                Packet::Incomplete
            }));
        }
        match (stage, kind.as_str()) {
            (Created, "response.in_progress") => {
                let mut data = self.bound_response(&mut fields)?;
                response(&mut data, "in_progress")?;
                self.stage = Progress;
            }
            (Created | Progress, "response.output_item.added") => {
                index(&mut fields, "output_index")?;
                let mut item = fields.remove("item")?.object()?;
                self.item = identity(&mut item)?;
                check(self.item != self.response && fields.is_empty())?;
                message(item, None)?;
                self.stage = Message;
            }
            (Message, "response.content_part.added") => {
                self.location(&mut fields)?;
                let part = fields.remove("part")?.object()?;
                check(fields.is_empty())?;
                if matches!(part.get("type"), Some(Value::Text(t)) if t == "refusal") {
                    return Some(Signal::Packet(Packet::Refused));
                }
                output_text(part, "")?;
                self.stage = Content;
            }
            (Content | Deltas, "response.output_text.delta") => {
                self.location(&mut fields)?;
                let delta = fields.remove("delta")?.text()?;
                if let Some(padding) = fields.remove("obfuscation") {
                    check(padding.text()?.len() <= 256)?;
                }
                empty(fields.remove("logprobs"))?;
                let from = self.text.len();
                check(fields.is_empty() && delta.len() <= MAX_OUTPUT_BYTES - from)?;
                self.text.push_str(&delta);
                self.stage = Deltas;
                return Some(Signal::Packet(Packet::Delta(&self.text[from..])));
            }
            (Deltas, "response.output_text.done") => {
                self.location(&mut fields)?;
                label(&mut fields, "text", &self.text)?;
                empty(fields.remove("logprobs"))?;
                check(fields.is_empty() && !self.text.is_empty())?;
                self.stage = TextDone;
                return Some(Signal::Packet(Packet::TextDone(&self.text)));
            }
            (TextDone, "response.content_part.done") => {
                self.location(&mut fields)?;
                output_text(fields.remove("part")?.object()?, &self.text)?;
                check(fields.is_empty())?;
                self.stage = PartDone;
            }
            (PartDone, "response.output_item.done") => {
                index(&mut fields, "output_index")?;
                self.final_item(fields.remove("item")?.object()?)?;
                check(fields.is_empty())?;
                self.stage = ItemDone;
            }
            (ItemDone, "response.completed") => {
                let mut data = self.bound_response(&mut fields)?;
                response(&mut data, "completed")?;
                self.final_item(data.remove("output")?.one()?)?;
                return Some(Signal::Packet(usage(
                    data.remove("usage")?.object()?,
                    &self.text,
                )?));
            }
            _ => return None,
        }
        Some(Signal::Metadata)
    }

    fn bound_response(&self, fields: &mut Object) -> Option<Object> {
        let mut data = fields.remove("response")?.object()?;
        check(fields.is_empty())?;
        label(&mut data, "id", &self.response)?;
        Some(data)
    }

    fn location(&self, fields: &mut Object) -> Option<()> {
        index(fields, "output_index")?;
        index(fields, "content_index")?;
        label(fields, "item_id", &self.item)
    }

    fn final_item(&self, mut item: Object) -> Option<()> {
        label(&mut item, "id", &self.item)?;
        message(item, Some(&self.text))
    }
}
