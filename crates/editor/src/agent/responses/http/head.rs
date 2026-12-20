//! Validate one final response. Never parse a raw HTTP connection here.
use super::{Failure, MAX_STREAM_BYTES, Rejection};
use crate::agent::responses::ENDPOINT;

pub const MAX_FIELDS: usize = 64;
pub const MAX_FIELD_BYTES: usize = 4096;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
const FIELD_OVERHEAD: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Http11,
    Http2,
}

/// One final decoded header section. Preserve duplicates, omit pseudo-fields
/// and reject invalid wire syntax at the host before constructing this value.
pub struct Head<'a> {
    pub endpoint: &'a str,
    pub verified_tls: bool,
    pub redirects: usize,
    pub protocol: Protocol,
    pub status: u16,
    pub fields: &'a [(&'a str, &'a str)],
}

impl Head<'_> {
    pub(super) fn validate(self, header_limit: usize) -> Result<Option<usize>, Failure> {
        use Failure::Http;
        use Rejection::*;
        if self.redirects != 0 || (300..400).contains(&self.status) {
            return Err(Http(Redirect));
        }
        if !self.verified_tls || self.endpoint != ENDPOINT {
            return Err(Http(Destination));
        }
        match self.status {
            200 => {}
            401 | 403 => return Err(Http(Denied)),
            429 => return Err(Http(Limited)),
            _ => return Err(Http(Status)),
        }
        if self.fields.len() > MAX_FIELDS {
            return Err(Http(Headers));
        }
        let mut remaining = header_limit;
        let mut typed = false;
        let mut length = None;
        let mut chunked = false;
        for &(name, raw) in self.fields {
            let size = name.len().saturating_add(raw.len());
            if size > MAX_FIELD_BYTES
                || name.is_empty()
                || !name.bytes().all(token)
                || !raw.bytes().all(|b| matches!(b, b'\t' | 0x20..=0x7e))
            {
                return Err(Http(Headers));
            }
            remaining = remaining
                .checked_sub(size + FIELD_OVERHEAD)
                .ok_or(Http(Headers))?;
            let value = raw.trim_matches([' ', '\t']);
            if name.eq_ignore_ascii_case("content-type") {
                if typed || !event_stream(value) {
                    return Err(Http(MediaType));
                }
                typed = true;
            } else if name.eq_ignore_ascii_case("content-length") {
                if length.is_some()
                    || chunked
                    || value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Http(Framing));
                }
                let n = value.parse::<usize>().map_err(|_| Failure::SizeLimit)?;
                if n > MAX_STREAM_BYTES {
                    return Err(Failure::SizeLimit);
                }
                length = Some(n);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                if chunked
                    || length.is_some()
                    || self.protocol != Protocol::Http11
                    || !value.eq_ignore_ascii_case("chunked")
                {
                    return Err(Http(Framing));
                }
                chunked = true;
            } else if ["location", "refresh"]
                .iter()
                .any(|key| name.eq_ignore_ascii_case(key))
            {
                return Err(Http(Redirect));
            } else if [
                "content-encoding",
                "content-range",
                "trailer",
                "upgrade",
                "connection",
                "keep-alive",
                "proxy-connection",
                "te",
            ]
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key))
            {
                return Err(Http(Framing));
            }
        }
        if !typed {
            return Err(Http(MediaType));
        }
        // A close-delimited HTTP/1.1 body cannot distinguish a clean end
        // from a truncated response. HTTP/2 has an explicit end-of-stream.
        if self.protocol == Protocol::Http11 && length.is_none() && !chunked {
            return Err(Http(Framing));
        }
        Ok(length)
    }
}

fn token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn event_stream(value: &str) -> bool {
    let mut parts = value.split(';').map(|s| s.trim_matches([' ', '\t']));
    parts
        .next()
        .is_some_and(|ty| ty.eq_ignore_ascii_case("text/event-stream"))
        && parts.next().is_none_or(|p| {
            p.eq_ignore_ascii_case("charset=utf-8") || p.eq_ignore_ascii_case("charset=\"utf-8\"")
        })
        && parts.next().is_none()
}
