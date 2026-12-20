//! Private JSON grammar for one already framed event. Validate the whole
//! record, including metadata the protocol layer will subsequently discard.
use super::super::{MAX_OUTPUT_BYTES, framing::MAX_DATA_BYTES, payload::escaped};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

const DEPTH: usize = 12;
const VALUES: usize = 1024;
const WIDTH: usize = 64;
const KEY_BYTES: usize = 128;
const NUMBER_BYTES: usize = 64;

pub(super) type Object = BTreeMap<String, Value>;

pub(super) enum Value {
    Null,
    Bool(bool),
    Number(String),
    Text(String),
    Object(Object),
    Array(Vec<Value>),
}

impl Value {
    pub(super) fn object(self) -> Option<Object> {
        match self {
            Self::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub(super) fn text(self) -> Option<String> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }

    pub(super) fn uint(self) -> Option<u64> {
        match self {
            Self::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => n.parse().ok(),
            _ => None,
        }
    }

    pub(super) fn one(self) -> Option<Object> {
        match self {
            Self::Array(mut items) if items.len() == 1 => items.pop()?.object(),
            _ => None,
        }
    }
}

pub(super) fn parse(data: &str) -> Option<Object> {
    if data.len() > MAX_DATA_BYTES {
        return None;
    }
    let mut reader = Reader {
        rest: data,
        left: VALUES,
    };
    let object = reader.value(DEPTH)?.object()?;
    reader.space();
    reader.rest.is_empty().then_some(object)
}

struct Reader<'a> {
    rest: &'a str,
    left: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\n', '\r', '\t']);
    }

    fn take(&mut self, token: char) -> bool {
        if let Some(tail) = self.rest.strip_prefix(token) {
            self.rest = tail;
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        self.left = self.left.checked_sub(1)?;
        self.space();
        Some(match self.rest.as_bytes().first()? {
            b'{' => {
                self.rest = &self.rest[1..];
                self.object(depth.checked_sub(1)?)?
            }
            b'[' => {
                self.rest = &self.rest[1..];
                self.array(depth.checked_sub(1)?)?
            }
            b'"' => Value::Text(self.string(MAX_OUTPUT_BYTES)?),
            b'n' => {
                self.rest = self.rest.strip_prefix("null")?;
                Value::Null
            }
            b't' => {
                self.rest = self.rest.strip_prefix("true")?;
                Value::Bool(true)
            }
            b'f' => {
                self.rest = self.rest.strip_prefix("false")?;
                Value::Bool(false)
            }
            _ => self.number()?,
        })
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        let mut fields = Object::new();
        self.space();
        if !self.take('}') {
            loop {
                if fields.len() == WIDTH {
                    return None;
                }
                self.space();
                let name = self.string(KEY_BYTES)?;
                self.space();
                // Compare decoded keys before reading the duplicate's value.
                if fields.contains_key(&name) || !self.take(':') {
                    return None;
                }
                fields.insert(name, self.value(depth)?);
                self.space();
                if self.take('}') {
                    break;
                }
                self.take(',').then_some(())?;
            }
        }
        Some(Value::Object(fields))
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        let mut items = Vec::new();
        self.space();
        if !self.take(']') {
            loop {
                if items.len() == WIDTH {
                    return None;
                }
                items.push(self.value(depth)?);
                self.space();
                if self.take(']') {
                    break;
                }
                self.take(',').then_some(())?;
            }
        }
        Some(Value::Array(items))
    }

    fn string(&mut self, limit: usize) -> Option<String> {
        self.rest = self.rest.strip_prefix('"')?;
        let mut out = String::new();
        loop {
            let c = self.rest.chars().next()?;
            self.rest = &self.rest[c.len_utf8()..];
            let decoded = match c {
                '"' => return Some(out),
                '\\' => escaped(&mut self.rest)?,
                '\0'..='\x1f' => return None,
                _ => c,
            };
            if decoded == '\0' || decoded.len_utf8() > limit - out.len() {
                return None;
            }
            out.push(decoded);
        }
    }

    fn digits(&mut self) -> Option<()> {
        let start = self.rest.len();
        self.rest = self.rest.trim_start_matches(|c: char| c.is_ascii_digit());
        (self.rest.len() < start).then_some(())
    }

    // Validate decimal syntax without floating-point conversion. Protocol
    // counts must additionally be plain, unsigned integers that fit u64.
    fn number(&mut self) -> Option<Value> {
        let start = self.rest;
        self.take('-');
        if !self.take('0') {
            self.digits()?;
        }
        if self.take('.') {
            self.digits()?;
        }
        if self.take('e') || self.take('E') {
            if !self.take('-') {
                self.take('+');
            }
            self.digits()?;
        }
        let length = start.len() - self.rest.len();
        (length <= NUMBER_BYTES).then(|| Value::Number(start[..length].to_owned()))
    }
}
