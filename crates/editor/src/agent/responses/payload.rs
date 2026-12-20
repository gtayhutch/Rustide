//! A fixed request template and the single allowed edit shape. The outer
//! response envelope must be validated separately by the transport adapter.
use super::{Failure, Inbox, MAX_BODY_BYTES, MAX_OUTPUT_TOKENS, MODEL, Run};
use crate::agent::MAX_REPLACEMENT_BYTES;
use std::fmt::{self, Write};

/// A defense against pasting common credential forms. The host and developer
/// still have to decide whether this selection is appropriate to disclose.
pub(super) fn apparent_credential(text: &str) -> bool {
    text.contains("PRIVATE KEY-----")
        || text
            .as_bytes()
            .windows(7)
            .any(|s| s.eq_ignore_ascii_case(b"bearer "))
        || text
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .any(|token| {
                token.len() >= 16
                    && ["sk-", "ghp_", "github_pat_"]
                        .iter()
                        .any(|prefix| token.starts_with(prefix))
            })
}

#[derive(Default)]
struct Body(String);

impl Write for Body {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > MAX_BODY_BYTES - self.0.len() {
            return Err(fmt::Error);
        }
        self.0.push_str(s);
        Ok(())
    }
}

impl Body {
    fn quoted(&mut self, value: &str) -> fmt::Result {
        self.write_char('"')?;
        for c in value.chars() {
            match c {
                '"' => self.write_str("\\\"")?,
                '\\' => self.write_str("\\\\")?,
                '\n' => self.write_str("\\n")?,
                '\r' => self.write_str("\\r")?,
                '\t' => self.write_str("\\t")?,
                // Keep directional overrides and line separators visible in
                // the exact body without changing the decoded UTF-8 text.
                '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' => write!(self, "\\u{:04x}", c as u32)?,
                c if c.is_control() => write!(self, "\\u{:04x}", c as u32)?,
                c => self.write_char(c)?,
            }
        }
        self.write_char('"')
    }

    fn request(&mut self, run: &Run<Inbox>) -> fmt::Result {
        write!(
            self,
            r#"{{"model":"{MODEL}","max_output_tokens":{MAX_OUTPUT_TOKENS},"stream":true,"background":false,"store":false,"tools":[],"input":["#
        )?;
        for (i, instruction) in run.instructions().iter().enumerate() {
            if i != 0 {
                self.write_char(',')?;
            }
            self.write_str(r#"{"role":"developer","content":"#)?;
            self.quoted(instruction)?;
            self.write_char('}')?;
        }
        for value in [&run.goal[..], &run.base.text()[run.range.clone()]] {
            self.write_str(r#",{"role":"user","content":"#)?;
            self.quoted(value)?;
            self.write_char('}')?;
        }
        self.write_str(r#"],"text":{"format":{"type":"json_schema","name":"edit","strict":true,"schema":{"type":"object","properties":{"replacement":{"type":"string"}},"required":["replacement"],"additionalProperties":false}}}}"#)
    }
}

pub(super) fn encode(run: &Run<Inbox>) -> Result<String, Failure> {
    let mut body = Body::default();
    body.request(run).map_err(|_| Failure::SizeLimit)?;
    Ok(body.0)
}

fn skip_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\r', '\n', '\t'])
}

fn code_unit(s: &mut &str) -> Option<u16> {
    let (hex, rest) = s.split_at_checked(4)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    *s = rest;
    u16::from_str_radix(hex, 16).ok()
}

pub(super) fn escaped(s: &mut &str) -> Option<char> {
    let (escape, rest) = s.split_at_checked(1)?;
    *s = rest;
    Some(match escape {
        "\"" => '"',
        "\\" => '\\',
        "/" => '/',
        "b" => '\x08',
        "f" => '\x0c',
        "n" => '\n',
        "r" => '\r',
        "t" => '\t',
        "u" => {
            let high = code_unit(s)?;
            if (0xd800..=0xdbff).contains(&high) {
                *s = s.strip_prefix("\\u")?;
                let low = code_unit(s)?;
                char::decode_utf16([high, low]).next()?.ok()?
            } else {
                char::from_u32(high.into())?
            }
        }
        _ => return None,
    })
}

/// Accept only a literal replacement key and a single JSON string. This
/// rejects duplicate keys, extra actions, trailing data and lone surrogates.
/// No nesting, general values, unbounded lookahead or recursive parsing.
pub(super) fn replacement(text: &str) -> Result<String, Failure> {
    let mut s = text;
    for token in ["{", "\"replacement\"", ":", "\""] {
        s = skip_space(s)
            .strip_prefix(token)
            .ok_or(Failure::InvalidCall)?;
    }
    let mut output = String::new();
    loop {
        let ch = s.chars().next().ok_or(Failure::Incomplete)?;
        s = &s[ch.len_utf8()..];
        let decoded = match ch {
            '"' => break,
            '\\' => escaped(&mut s).ok_or(Failure::InvalidCall)?,
            '\0'..='\x1f' => return Err(Failure::InvalidCall),
            _ => ch,
        };
        if decoded == '\0' {
            return Err(Failure::InvalidCall);
        }
        if decoded.len_utf8() > MAX_REPLACEMENT_BYTES - output.len() {
            return Err(Failure::SizeLimit);
        }
        output.push(decoded);
    }
    if skip_space(s).strip_prefix('}').map(skip_space) != Some("") {
        return Err(Failure::InvalidCall);
    }
    Ok(output)
}
