//! A single HTTP/2 header section, fed incrementally by a trusted decoder.
//! The host still owns wire syntax, stream identity, HPACK and its working
//! memory. It must abort decoding on the first error and never reuse the link.
use super::{Body, Failure, MAX_FIELD_BYTES, Protocol, Rejection, Response, head};

/// One HEADERS and up to six CONTINUATION payloads, including the last.
pub const MAX_H2_FRAGMENTS: usize = 7;

const INVALID: Failure = Failure::Http(Rejection::Headers);

/// Report each payload length before buffering or decoding the payload.
/// Deliver the status once, then nonempty name and value slices in order.
/// End every ordinary field separately, even if its value is empty.
pub enum H2Part<'a> {
    Fragment {
        payload_bytes: usize,
        end_headers: bool,
    },
    Status(u16),
    Name(&'a [u8]),
    Value(&'a [u8]),
    EndField,
}

/// One fixed scratch field, reused without accumulating a list.
#[must_use]
pub struct H2Headers {
    response: Option<Response>,
    fields: head::Fields,
    fragments: usize,
    payload: usize,
    final_fragment: bool,
    status: bool,
    scratch: [u8; MAX_FIELD_BYTES],
    name_len: usize,
    used: usize,
}

impl Response {
    /// Start before decoding the first HEADERS payload. Enforce the selected
    /// ceiling separately on encoded payloads and expanded field sizes.
    pub fn h2_headers(
        self,
        endpoint: &str,
        verified_tls: bool,
        redirects: usize,
    ) -> Result<H2Headers, Failure> {
        self.ready()?;
        let fields = head::peer(endpoint, verified_tls, redirects)
            .and_then(|()| head::Fields::new(Protocol::Http2, self.header_limit));
        let fields = match fields {
            Ok(fields) => fields,
            Err(reason) => {
                self.output.end(Err(reason));
                return Err(reason);
            }
        };
        Ok(H2Headers {
            response: Some(self),
            fields,
            fragments: 0,
            payload: 0,
            final_fragment: false,
            status: false,
            scratch: [0; MAX_FIELD_BYTES],
            name_len: 0,
            used: 0,
        })
    }
}

impl H2Headers {
    /// Maximum additional bytes for this ordinary field, including its name.
    /// The separate status charge is already reserved. Query before expanding
    /// a literal and at bounded intervals, even if no output was produced.
    pub fn remaining_field_bytes(&self) -> Result<usize, Failure> {
        self.response.as_ref().ok_or(Failure::NotRunning)?.ready()?;
        Ok(self.fields.capacity().saturating_sub(self.used))
    }

    /// End a malformed or incomplete wire section without publishing a head.
    /// Never pass peer-provided error details to the editor.
    pub fn reject(self) {
        if let Some(response) = self.response
            && response.ready().is_ok()
        {
            response.output.end(Err(INVALID));
        }
    }

    /// Check revocation on each callback, including a continuation that
    /// produces no fields. Never restart this section after an error.
    pub fn push(&mut self, part: H2Part<'_>) -> Result<(), Failure> {
        let response = self.response.as_ref().ok_or(Failure::NotRunning)?;
        if let Err(reason) = response.ready() {
            self.response = None;
            return Err(reason);
        }
        if let Err(reason) = self.accept(part, response.header_limit) {
            let response = self.response.take().ok_or(Failure::NotRunning)?;
            response.output.end(Err(reason));
            return Err(reason);
        }
        Ok(())
    }

    fn accept(&mut self, part: H2Part<'_>, limit: usize) -> Result<(), Failure> {
        match part {
            H2Part::Fragment {
                payload_bytes,
                end_headers,
            } => {
                // The final payload must fit within the same count.
                if self.final_fragment
                    || (!end_headers && self.fragments == MAX_H2_FRAGMENTS - 1)
                    || payload_bytes > limit - self.payload
                {
                    return Err(INVALID);
                }
                self.fragments += 1;
                self.payload += payload_bytes;
                self.final_fragment = end_headers;
            }
            H2Part::Status(code) if self.payload > 0 && !self.status => {
                head::status(code)?;
                self.status = true;
            }
            H2Part::Name(bytes) if self.status && self.name_len == self.used => {
                self.append(bytes)?;
                self.name_len = self.used;
            }
            H2Part::Value(bytes) if self.name_len > 0 => self.append(bytes)?,
            H2Part::EndField if self.name_len > 0 => {
                let (name, value) = self.scratch[..self.used].split_at(self.name_len);
                self.fields.add(
                    str::from_utf8(name).map_err(|_| INVALID)?,
                    str::from_utf8(value).map_err(|_| INVALID)?,
                )?;
                self.name_len = 0;
                self.used = 0;
            }
            _ => return Err(INVALID),
        }
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        if bytes.is_empty() {
            return Err(INVALID);
        }
        let end = self.used.checked_add(bytes.len()).ok_or(INVALID)?;
        self.fields.check_size(end)?;
        self.scratch[self.used..end].copy_from_slice(bytes);
        self.used = end;
        Ok(())
    }

    /// Call only after successful decoder completion for the final fragment.
    /// No head is queued while the section or the last field is incomplete.
    pub fn finish(self) -> Result<Body, Failure> {
        let response = self.response.ok_or(Failure::NotRunning)?;
        response.ready()?;
        let length = if self.final_fragment && self.status && self.used == 0 {
            self.fields.finish()
        } else {
            Err(INVALID)
        };
        response.deliver_head(length)
    }
}
