//! Narrow policy for already parsed HTTP responses. The trusted host owns
//! TLS, HTTP parsing, transfer decoding and the actual I/O. No socket here.
mod h2;
mod head;
pub mod setup;
use super::{
    Access, Failure,
    credentials::SetupGuard,
    framing::MAX_STREAM_BYTES,
    transport::{CHUNK_BYTES, Output},
};
pub use h2::{H2Headers, H2Part, MAX_H2_FRAGMENTS};
pub use head::{Head, MAX_FIELD_BYTES, MAX_FIELDS, MAX_HEADER_BYTES, Protocol};
use std::fmt;

/// The host attests to the effective client configuration before issuance.
/// Checking the final URL alone cannot prevent disclosure on a redirect.
#[derive(Clone, Copy)]
pub struct Settings {
    pub verify_tls: bool,
    pub redirects: usize,
    pub retries: usize,
    pub ambient_proxy: bool,
    pub cookies: bool,
    pub auto_decompress: bool,
    pub header_limit: usize,
}

impl Settings {
    pub const STRICT: Self = Self {
        verify_tls: true,
        redirects: 0,
        retries: 0,
        ambient_proxy: false,
        cookies: false,
        auto_decompress: false,
        header_limit: MAX_HEADER_BYTES,
    };

    pub(super) fn check(self) -> Result<(), Access> {
        if self.verify_tls
            && self.redirects == 0
            && self.retries == 0
            && !self.ambient_proxy
            && !self.cookies
            && !self.auto_decompress
            && (1..=MAX_HEADER_BYTES).contains(&self.header_limit)
        {
            Ok(())
        } else {
            Err(Access::Denied)
        }
    }
}

/// Keep untrusted status text, URLs, headers and error bodies out of errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    Destination,
    Redirect,
    Denied,
    Limited,
    Status,
    Headers,
    MediaType,
    Framing,
    Backpressure,
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Destination => "The response did not come from the approved HTTPS destination.",
            Self::Redirect => "The provider response violated the no-redirect policy.",
            Self::Denied => "The provider refused access. Check the selected account.",
            Self::Limited => "The provider reported a limit. Check rate and account limits.",
            Self::Status => "The provider returned an unexpected HTTP status.",
            Self::Headers => "The response headers were invalid or exceeded local limits.",
            Self::MediaType => "Expected a UTF-8 event stream.",
            Self::Framing => "Unsupported or conflicting HTTP response framing.",
            Self::Backpressure => "The host did not wait for queued input to drain.",
        })
    }
}

/// Per-dispatch response sink. Dropping without a clean end interrupts the
/// review. Never turn a transport error into an empty successful read.
#[must_use]
pub struct Response {
    output: Output,
    header_limit: usize,
    setup: SetupGuard,
}

impl Response {
    pub(super) fn new(output: Output, header_limit: usize, setup: SetupGuard) -> Self {
        Self {
            output,
            header_limit,
            setup,
        }
    }

    /// The host must preserve duplicate field lines and enforce the limits
    /// while parsing. This step validates borrowed metadata without copying.
    pub fn begin(self, head: Head<'_>) -> Result<Body, Failure> {
        self.ready()?;
        let length = head.validate(self.header_limit);
        self.deliver_head(length)
    }

    fn ready(&self) -> Result<(), Failure> {
        if self.setup.valid() && self.output.active() {
            Ok(())
        } else {
            Err(Failure::NotRunning)
        }
    }

    fn deliver_head(self, length: Result<Option<usize>, Failure>) -> Result<Body, Failure> {
        if !self.output.active() {
            return Err(Failure::NotRunning);
        }
        let length = match length {
            Ok(length) => length,
            Err(reason) => {
                self.output.end(Err(reason));
                return Err(reason);
            }
        };
        if !self.output.head() {
            return Err(Failure::NotRunning);
        }
        Ok(Body {
            output: Some(self.output),
            length,
            received: 0,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Flow {
    Ready,
    /// The chunk is retained. Pause host reads and call flush later.
    Backpressured,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Verified protocol completion, including transfer framing.
    Complete,
    Trailers,
    Interrupted,
}

#[must_use]
pub struct Body {
    output: Option<Output>,
    length: Option<usize>,
    received: usize,
}

impl Body {
    /// Pass one nonempty, transfer-decoded chunk. The whole slice is
    /// accepted on either successful outcome. Never replay a retained chunk.
    pub fn write(&mut self, bytes: &[u8]) -> Result<Flow, Failure> {
        let output = self.output.as_mut().ok_or(Failure::NotRunning)?;
        if !output.active() {
            return Err(Failure::NotRunning);
        }
        let reason = if output.pending() {
            Failure::Http(Rejection::Backpressure)
        } else if bytes.is_empty() {
            Failure::Http(Rejection::Framing)
        } else if bytes.len() > CHUNK_BYTES || bytes.len() > MAX_STREAM_BYTES - self.received {
            Failure::SizeLimit
        } else if self.length.is_some_and(|n| self.received + bytes.len() > n) {
            Failure::Http(Rejection::Framing)
        } else {
            self.received += bytes.len();
            return flow(output.chunk(bytes));
        };
        self.output
            .take()
            .ok_or(Failure::NotRunning)?
            .end(Err(reason));
        Err(reason)
    }

    pub fn flush(&mut self) -> Result<Flow, Failure> {
        let output = self.output.as_mut().ok_or(Failure::NotRunning)?;
        flow(output.flush())
    }

    /// Only a matching clean end can release the final proposal. This never
    /// waits for a free queue slot, even when the last chunk filled it.
    pub fn finish(mut self, end: End) -> Result<(), Failure> {
        let output = self.output.take().ok_or(Failure::NotRunning)?;
        if !output.active() {
            return Err(Failure::NotRunning);
        }
        let result = match end {
            End::Interrupted => Err(Failure::Interrupted),
            End::Trailers => Err(Failure::Http(Rejection::Framing)),
            End::Complete if output.pending() => Err(Failure::Http(Rejection::Backpressure)),
            End::Complete if self.length.is_some_and(|n| n != self.received) => {
                Err(Failure::Interrupted)
            }
            End::Complete => Ok(()),
        };
        output.end(result);
        result
    }
}

fn flow(ready: Option<bool>) -> Result<Flow, Failure> {
    match ready {
        Some(true) => Ok(Flow::Ready),
        Some(false) => Ok(Flow::Backpressured),
        None => Err(Failure::NotRunning),
    }
}
