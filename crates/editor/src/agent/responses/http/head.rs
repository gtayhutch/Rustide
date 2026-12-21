//! Validate one final response. Never parse a raw HTTP connection here.
use super::{Failure, MAX_STREAM_BYTES, Rejection};
use crate::agent::responses::ENDPOINT;

pub const MAX_FIELDS: usize = 64;
pub const MAX_FIELD_BYTES: usize = 4096;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
const FIELD_OVERHEAD: usize = 32;
const H2_STATUS_BYTES: usize = FIELD_OVERHEAD + ":status".len() + 3;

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
        peer(self.endpoint, self.verified_tls, self.redirects)?;
        status(self.status)?;
        if self.fields.len() > MAX_FIELDS {
            return Err(Failure::Http(Rejection::Headers));
        }
        let mut fields = Fields::new(self.protocol, header_limit)?;
        for &(name, value) in self.fields {
            fields.add(name, value)?;
        }
        fields.finish()
    }
}

pub(super) fn peer(endpoint: &str, verified_tls: bool, redirects: usize) -> Result<(), Failure> {
    if redirects != 0 {
        return Err(Failure::Http(Rejection::Redirect));
    }
    if !verified_tls || endpoint != ENDPOINT {
        return Err(Failure::Http(Rejection::Destination));
    }
    Ok(())
}

pub(super) fn status(code: u16) -> Result<(), Failure> {
    use Failure::Http;
    use Rejection::*;
    match code {
        200 => Ok(()),
        300..=399 => Err(Http(Redirect)),
        401 | 403 => Err(Http(Denied)),
        429 => Err(Http(Limited)),
        _ => Err(Http(Status)),
    }
}

pub(super) struct Fields {
    protocol: Protocol,
    count: usize,
    remaining: usize,
    typed: bool,
    length: Option<usize>,
    chunked: bool,
}

impl Fields {
    pub(super) fn new(protocol: Protocol, limit: usize) -> Result<Self, Failure> {
        // The selected H2 profile rejects equality and includes the one
        // required pseudo-field. HTTP/1.1 caps ordinary fields inclusively.
        let remaining = match protocol {
            Protocol::Http2 => limit
                .checked_sub(H2_STATUS_BYTES + 1)
                .ok_or(Failure::Http(Rejection::Headers))?,
            Protocol::Http11 => limit,
        };
        Ok(Self {
            protocol,
            count: 0,
            remaining,
            typed: false,
            length: None,
            chunked: false,
        })
    }

    pub(super) fn capacity(&self) -> usize {
        if self.count == MAX_FIELDS {
            return 0;
        }
        self.remaining
            .saturating_sub(FIELD_OVERHEAD)
            .min(MAX_FIELD_BYTES)
    }

    pub(super) fn check_size(&self, size: usize) -> Result<(), Failure> {
        if size == 0 || size > self.capacity() {
            return Err(Failure::Http(Rejection::Headers));
        }
        Ok(())
    }

    pub(super) fn add(&mut self, name: &str, raw: &str) -> Result<(), Failure> {
        use Failure::Http;
        use Rejection::*;
        let size = name.len().saturating_add(raw.len());
        self.check_size(size)?;
        if name.is_empty()
            || !name.bytes().all(token)
            || !raw.bytes().all(|b| matches!(b, b'\t' | 0x20..=0x7e))
        {
            return Err(Http(Headers));
        }
        self.remaining -= size + FIELD_OVERHEAD;
        self.count += 1;
        let value = raw.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-type") {
            if self.typed || !event_stream(value) {
                return Err(Http(MediaType));
            }
            self.typed = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            if self.length.is_some()
                || self.chunked
                || value.is_empty()
                || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(Http(Framing));
            }
            let n = value.parse::<usize>().map_err(|_| Failure::SizeLimit)?;
            if n > MAX_STREAM_BYTES {
                return Err(Failure::SizeLimit);
            }
            self.length = Some(n);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if self.chunked
                || self.length.is_some()
                || self.protocol != Protocol::Http11
                || !value.eq_ignore_ascii_case("chunked")
            {
                return Err(Http(Framing));
            }
            self.chunked = true;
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
        Ok(())
    }

    pub(super) fn finish(self) -> Result<Option<usize>, Failure> {
        use Failure::Http;
        use Rejection::*;
        if !self.typed {
            return Err(Http(MediaType));
        }
        // A close-delimited HTTP/1.1 body cannot distinguish a clean end
        // from a truncated response. HTTP/2 has an explicit end-of-stream.
        if self.protocol == Protocol::Http11 && self.length.is_none() && !self.chunked {
            return Err(Http(Framing));
        }
        Ok(self.length)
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
