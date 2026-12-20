//! Small, nonrecursive grammar. Unsupported syntax is an error even in
//! unrelated fields, so a continuation can never introduce a false edge.
use super::{
    Error, ErrorKind::*, Evidence, Input, MAX_BYTES, MAX_LINE_BYTES, MAX_LINES, MAX_LIST_ITEMS,
    Source,
};
use std::collections::BTreeSet;
use std::sync::Arc;

#[derive(Copy, Clone)]
pub(super) struct Token<'a> {
    pub text: &'a str,
    quoted: bool,
    source: &'a Arc<Source>,
    start: usize,
    line: usize,
    line_start: usize,
}

impl<'a> Token<'a> {
    fn slice(self, start: usize, end: usize) -> Self {
        Self {
            text: &self.text[start..end],
            start: self.start + start,
            ..self
        }
    }

    fn trim(self) -> Self {
        let text = self.text.trim_start_matches(' ');
        Self {
            start: self.start + self.text.len() - text.len(),
            text: text.trim_end_matches(' '),
            ..self
        }
    }

    pub fn evidence(self) -> Evidence {
        Evidence {
            source: self.source.clone(),
            range: self.start..self.start + self.text.len(),
            line: self.line,
            byte_column: self.start - self.line_start + 1,
        }
    }

    pub fn error(self, kind: super::ErrorKind) -> Error {
        Error {
            kind,
            evidence: self.evidence(),
        }
    }

    /// Quoting can delimit a simple value, but cannot change its bytes.
    /// This lets a name or condition link directly to the editable token.
    pub fn scalar(self) -> Result<Self, Error> {
        let text = self.text;
        if text.is_empty() {
            return Err(self.error(Malformed));
        }
        if text.starts_with(['\'', '"']) {
            let quote = text.as_bytes()[0] as char;
            if text.len() < 2 || !text.ends_with(quote) {
                return Err(self.error(Malformed));
            }
            let inner = self.slice(1, text.len() - 1);
            if inner.text.contains(quote) || (quote == '"' && inner.text.contains('\\')) {
                return Err(self.error(Unsupported));
            }
            return Ok(Self {
                quoted: true,
                ..inner
            });
        }
        if text.starts_with(['&', '*', '!', '|', '>', '%', '@', '`', '#', '?', ':', ','])
            || text == "-"
            || text.starts_with("- ")
            || text.contains(['[', ']', '{', '}', '\'', '"'])
            || text.contains(": ")
            || text.ends_with(':')
        {
            return Err(self.error(Unsupported));
        }
        Ok(self)
    }

    /// Reject ambiguous plain values where Compose needs strings. Nothing
    /// coerces a YAML number, null or boolean into a command or a service.
    pub fn is_string(self) -> bool {
        if self.quoted {
            return true;
        }
        let text = self.text;
        let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
        for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
            if let Some(digits) = unsigned.strip_prefix(prefix) {
                return digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix));
            }
        }
        !["~", "null", "true", "false", ".nan"]
            .iter()
            .any(|word| text.eq_ignore_ascii_case(word))
            && !unsigned.eq_ignore_ascii_case(".inf")
            && text.parse::<f64>().is_err()
    }

    fn inline_list(self) -> Result<Vec<Self>, Error> {
        if !self.text.starts_with('[') || !self.text.ends_with(']') {
            return Err(self.error(Unsupported));
        }
        let items = self.slice(1, self.text.len() - 1).trim();
        let mut list = Vec::new();
        if !items.text.is_empty() {
            let mut start = 0;
            for end in separators(items.text, b',').chain([items.text.len()]) {
                let item = items.slice(start, end).trim();
                if list.len() == MAX_LIST_ITEMS {
                    return Err(item.error(Limit));
                }
                list.push(item.scalar()?);
                start = end + 1;
            }
        }
        Ok(list)
    }
}

// All separators and quotes are ASCII. Every returned index is a UTF-8 boundary.
// A scalar with an escaped or unmatched quote is rejected by scalar().
fn separators(text: &str, separator: u8) -> impl Iterator<Item = usize> + '_ {
    let mut quote = None;
    text.bytes().enumerate().filter_map(move |(i, b)| {
        if quote == Some(b) {
            quote = None;
        } else if quote.is_none() {
            if matches!(b, b'\'' | b'"') {
                quote = Some(b);
            } else if b == separator {
                return Some(i);
            }
        }
        None
    })
}

#[derive(Clone, Copy)]
pub(super) struct Line<'a> {
    indent: usize,
    token: Token<'a>,
}

pub(super) fn origin(input: &Input) -> Token<'_> {
    Token {
        text: "",
        source: &input.source,
        quoted: false,
        start: 0,
        line: 1,
        line_start: 0,
    }
}

pub(super) fn lines(input: &Input) -> Result<Vec<Line<'_>>, Error> {
    let mut text = input.snapshot.text();
    if text.len() > MAX_BYTES {
        return Err(origin(input).error(Limit));
    }
    let mut rows = Vec::new();
    let mut cursor = origin(input);
    while !text.is_empty() {
        let end = text.find(['\r', '\n']).unwrap_or(text.len());
        if end > MAX_LINE_BYTES || cursor.line > MAX_LINES {
            return Err(cursor.error(Limit));
        }
        let raw = &text[..end];
        let bom = if cursor.start == 0 && raw.starts_with('\u{feff}') {
            3
        } else {
            0
        };
        let raw = &raw[bom..];
        let line = Token {
            start: cursor.start + bom,
            text: raw,
            ..cursor
        };
        if raw.contains('\t') {
            return Err(line.error(Indentation));
        }
        if raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{feff}' | '\u{2028}' | '\u{2029}'))
        {
            return Err(line.error(Malformed));
        }
        let comment = separators(raw, b'#')
            .find(|&i| i == 0 || raw.as_bytes()[i - 1] == b' ')
            .unwrap_or(raw.len());
        let token = line.slice(0, comment).trim();
        if !token.text.is_empty() {
            let indent = token.start - line.start;
            if rows.is_empty() && indent != 0 {
                return Err(token.error(Indentation));
            }
            // Only a doubled dollar is literal. Never consult the environment.
            let mut chars = token.text.bytes();
            while let Some(ch) = chars.next() {
                if ch == b'$' && chars.next() != Some(b'$') {
                    return Err(token.error(Interpolation));
                }
            }
            rows.push(Line { indent, token });
        }
        let newline = if text[end..].starts_with("\r\n") {
            2
        } else {
            usize::from(end < text.len())
        };
        text = &text[end + newline..];
        cursor.start += end + newline;
        cursor.line_start = cursor.start;
        cursor.line += 1;
    }
    Ok(rows)
}

#[derive(Clone, Copy)]
pub(super) struct Field<'a> {
    pub key: Token<'a>,
    pub value: Token<'a>,
    pub children: &'a [Line<'a>],
    head: Token<'a>,
}

impl<'a> Field<'a> {
    pub fn declaration(self) -> Evidence {
        let mut span = self.head.evidence();
        if let Some(last) = self.children.last() {
            span.range.end = last.token.start + last.token.text.len();
        }
        span
    }

    pub fn contents(self) -> Evidence {
        if let Some(first) = self.children.first() {
            let mut span = first.token.evidence();
            span.range.end = self.declaration().range.end;
            span
        } else {
            self.value.evidence()
        }
    }

    pub fn mapping(self) -> Result<Vec<Self>, Error> {
        if self.value.text == "{}" {
            return Ok(Vec::new());
        }
        if !self.value.text.is_empty() {
            return Err(self.value.error(Unsupported));
        }
        if self.children.is_empty() {
            return Err(self.key.error(Malformed));
        }
        mapping(self.children)
    }

    pub fn is_list(self) -> bool {
        self.value.text.starts_with('[')
            || self
                .children
                .first()
                .is_some_and(|l| l.token.text.starts_with("- "))
    }

    pub fn list(self) -> Result<Vec<Token<'a>>, Error> {
        let Some(first) = self.children.first() else {
            return self.value.inline_list();
        };
        let mut items = Vec::new();
        for row in self.children {
            let token = row.token;
            if row.indent != first.indent {
                return Err(token.error(Indentation));
            }
            if !token.text.starts_with("- ") {
                return Err(token.error(Malformed));
            }
            if items.len() == MAX_LIST_ITEMS {
                return Err(token.error(Limit));
            }
            items.push(token.slice(2, token.text.len()).trim().scalar()?);
        }
        Ok(items)
    }

    pub fn boolean(self) -> Result<bool, Error> {
        match self.value.text {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(self.value.error(Malformed)),
        }
    }
}

/// Split a single indentation level. Only specific supported fields descend
/// into children. There is no recursion through arbitrary project structure.
pub(super) fn mapping<'a>(mut lines: &'a [Line<'a>]) -> Result<Vec<Field<'a>>, Error> {
    let mut fields = Vec::new();
    let mut keys = BTreeSet::new();
    let Some(first) = lines.first() else {
        return Ok(fields);
    };
    while let Some((row, tail)) = lines.split_first() {
        let head = row.token;
        if row.indent != first.indent {
            return Err(head.error(Indentation));
        }
        let Some(split) = head.text.find(':') else {
            return Err(head.error(Malformed));
        };
        let key = head.slice(0, split).trim().scalar()?;
        if key.text.is_empty() || key.text == "<<" {
            return Err(key.error(Unsupported));
        }
        if !keys.insert(key.text) {
            return Err(key.error(Duplicate));
        }
        let after = head.slice(split + 1, head.text.len());
        if !after.text.is_empty() && !after.text.starts_with(' ') {
            return Err(after.error(Malformed));
        }
        let value = after.trim();
        let len = tail.iter().take_while(|l| l.indent > first.indent).count();
        let (children, rest) = tail.split_at(len);
        if !value.text.is_empty() && !children.is_empty() {
            return Err(children[0].token.error(Indentation));
        }
        fields.push(Field {
            head,
            key,
            value,
            children,
        });
        lines = rest;
    }
    Ok(fields)
}
