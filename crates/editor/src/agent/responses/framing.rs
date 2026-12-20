//! Bounded framing for a single foreground response. The caller separately
//! validates the event envelope and the provider's terminal status.

use std::fmt;

pub const MAX_STEP_BYTES: usize = 16 * 1024;
pub const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LINES: usize = 16_384;
pub const MAX_LINE_BYTES: usize = 256 * 1024;
pub const MAX_FIELDS: usize = 64;
pub const MAX_NAME_BYTES: usize = 128;
pub const MAX_DATA_BYTES: usize = 256 * 1024;
pub const MAX_RECORDS: usize = 2_048;

/// Untrusted wire data. No event, even one named response.completed, grants
/// authority to finish a run or publish a proposal.
pub struct Event<'a> {
    pub name: Option<&'a str>,
    pub data: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    StreamLimit,
    LineCount,
    LineLimit,
    FieldLimit,
    NameLimit,
    DataLimit,
    RecordLimit,
    InvalidUtf8,
    InvalidField,
    InvalidControl,
    MissingData,
    Incomplete,
    Cancelled,
    Finished,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StreamLimit => "stream byte limit exceeded",
            Self::LineCount => "too many stream lines",
            Self::LineLimit => "stream line too long",
            Self::FieldLimit => "too many event fields",
            Self::NameLimit => "event name too long",
            Self::DataLimit => "event data too long",
            Self::RecordLimit => "too many stream events",
            Self::InvalidUtf8 => "invalid stream encoding",
            Self::InvalidField => "invalid or unsupported event field",
            Self::InvalidControl => "invalid stream control byte",
            Self::MissingData => "event is missing data",
            Self::Incomplete => "empty or incomplete event stream",
            Self::Cancelled => "event stream cancelled",
            Self::Finished => "event stream already closed",
        })
    }
}

impl std::error::Error for Error {}

#[derive(Default)]
pub struct Framer {
    line: Vec<u8>,
    name: String,
    data: String,
    has_data: bool,
    after_cr: bool,
    bytes: usize,
    outstanding: usize,
    lines: usize,
    fields: usize,
    records: usize,
    terminal: Option<Error>,
}

impl Framer {
    /// Consume at most MAX_STEP_BYTES and return at most one borrowed record.
    /// Resume with the unconsumed suffix, including after Ok(None). An empty
    /// slice is idle input, never EOF. All failures are terminal.
    pub fn next(&mut self, input: &mut &[u8]) -> Result<Option<Event<'_>>, Error> {
        if let Some(error) = self.terminal {
            return Err(error);
        }
        if self.fields == 0 {
            self.name.clear();
            self.data.clear();
        }
        match self.consume(input) {
            Ok(true) => Ok(Some(Event {
                name: (!self.name.is_empty()).then_some(self.name.as_str()),
                data: &self.data,
            })),
            Ok(false) => Ok(None),
            Err(error) => Err(self.stop(error)),
        }
    }

    /// Require at least one dispatched record and no truncated final line or
    /// pending fields. Call only once all input, including any suffix, is drained.
    pub fn finish(&mut self) -> Result<(), Error> {
        if let Some(error) = self.terminal {
            return Err(error);
        }
        if self.records == 0 || self.outstanding != 0 || !self.line.is_empty() || self.fields != 0 {
            return Err(self.stop(Error::Incomplete));
        }
        self.stop(Error::Finished);
        Ok(())
    }

    pub fn cancel(&mut self) {
        if self.terminal.is_none() {
            self.stop(Error::Cancelled);
        }
    }

    fn stop(&mut self, error: Error) -> Error {
        *self = Self {
            terminal: Some(error),
            ..Self::default()
        };
        error
    }

    fn consume(&mut self, input: &mut &[u8]) -> Result<bool, Error> {
        // Protect against premature finish when the caller forgets a suffix.
        // The caller still owns the order and integrity of those bytes.
        self.outstanding = self.outstanding.max(input.len());
        for _ in 0..MAX_STEP_BYTES {
            let Some((&byte, rest)) = input.split_first() else {
                break;
            };
            if self.bytes == MAX_STREAM_BYTES {
                return Err(Error::StreamLimit);
            }
            *input = rest;
            self.bytes += 1;
            self.outstanding -= 1;
            // A CR terminates immediately. Its optional LF may arrive in a
            // different chunk or after the caller handled a complete record.
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if self.lines == MAX_LINES {
                return Err(Error::LineCount);
            }
            if matches!(byte, b'\r' | b'\n') {
                self.after_cr = byte == b'\r';
                self.lines += 1;
                let ready = self.end_line()?;
                self.line.clear();
                if ready {
                    return Ok(true);
                }
            } else {
                if byte.is_ascii_control() && byte != b'\t' {
                    return Err(Error::InvalidControl);
                }
                if self.line.len() == MAX_LINE_BYTES {
                    return Err(Error::LineLimit);
                }
                self.line.push(byte);
            }
        }
        Ok(false)
    }

    fn end_line(&mut self) -> Result<bool, Error> {
        let mut line = std::str::from_utf8(&self.line).map_err(|_| Error::InvalidUtf8)?;
        if self.lines == 1 {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.starts_with(':') {
            return Ok(false);
        }
        if line.is_empty() {
            if self.fields == 0 {
                return Ok(false);
            }
            if !self.has_data {
                return Err(Error::MissingData);
            }
            self.records += 1;
            self.fields = 0;
            self.has_data = false;
            return Ok(true);
        }
        if self.records == MAX_RECORDS {
            return Err(Error::RecordLimit);
        }
        if self.fields == MAX_FIELDS {
            return Err(Error::FieldLimit);
        }
        self.fields += 1;
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => {
                if value.len() > MAX_NAME_BYTES {
                    return Err(Error::NameLimit);
                }
                if !self.name.is_empty()
                    || value.is_empty()
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    return Err(Error::InvalidField);
                }
                self.name.push_str(value);
            }
            "data" => {
                let additional = usize::from(self.has_data) + value.len();
                if additional > MAX_DATA_BYTES - self.data.len() {
                    return Err(Error::DataLimit);
                }
                self.data.reserve_exact(additional);
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            _ => return Err(Error::InvalidField),
        }
        Ok(false)
    }
}
