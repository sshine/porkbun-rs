//! Error types.
//!
//! Errors are `Clone` because one failed batch is delivered to every caller
//! whose domain rode in it. Transport failures are stored as text rather than
//! as `reqwest::Error` for the same reason, and because `reqwest::Error`
//! renders the URL it was working on: stripping the query before formatting
//! keeps a credential out of a log even if a future endpoint puts one there.

use std::time::Duration;

use reqwest::{Method, StatusCode};

use crate::ratelimit::Bucket;

/// Result alias used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Anything that can go wrong talking to Porkbun or using the queue.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The request never produced a response, or the body could not be read.
    #[error("HTTP transport error: {message}")]
    Transport {
        /// The transport error, with any query string removed.
        message: String,
    },

    /// A request URL could not be built.
    #[error("could not build request URL: {0}")]
    Url(String),

    /// The server answered with a status or body the client treats as an
    /// error.
    #[error("{method} {path} failed with HTTP {status}: {detail}")]
    Api {
        /// Status code of the response.
        status: StatusCode,
        /// Request method, for context in logs.
        method: Method,
        /// Request path, for context in logs. Query strings are stripped.
        path: String,
        /// Porkbun's machine-readable error code, when it sent one.
        code: Option<String>,
        /// A one-line rendering of the error.
        detail: String,
    },

    /// The response body did not match the expected shape.
    #[error("could not decode response body as {expected}: {message}")]
    Decode {
        /// Name of the Rust type the body was being decoded into.
        expected: &'static str,
        /// The raw body, truncated to a sane length for diagnostics.
        body: String,
        /// The underlying serde error.
        message: String,
    },

    /// Serializing a request body failed.
    #[error("could not encode request body: {0}")]
    Encode(String),

    /// The client's own limiter would have to wait longer than
    /// [`max_wait`](crate::RateLimitConfig::max_wait) allows.
    ///
    /// No request was sent. Retrying later is the only remedy.
    #[error(
        "local rate limit for {bucket} would block for {wait:.1?}, over the limit of {max_wait:.1?}"
    )]
    RateLimitWouldBlock {
        /// The bucket whose window is exhausted.
        bucket: Bucket,
        /// How long the limiter wanted to sleep.
        wait: Duration,
        /// The configured ceiling.
        max_wait: Duration,
    },

    /// The server kept answering `429` until the retry budget ran out.
    #[error("still rate limited after {attempts} attempts")]
    RateLimited {
        /// Number of attempts made, including the first.
        attempts: u32,
        /// `Retry-After` from the final response, if it had one.
        retry_after: Option<Duration>,
        /// The final response's message, or a summary.
        detail: String,
    },

    /// The queue was asked to stop and refused the pending work.
    #[error("the request queue is shut down")]
    Shutdown,

    /// The queue actor is gone.
    #[error("the request queue is closed")]
    QueueClosed,

    /// A value failed client-side validation.
    #[error("{0}")]
    Invalid(String),
}

impl Error {
    /// Wraps a transport failure with its URL's query string removed.
    pub(crate) fn transport(mut error: reqwest::Error) -> Self {
        if let Some(url) = error.url_mut() {
            url.set_query(None);
            url.set_fragment(None);
        }
        Self::Transport {
            message: error.to_string(),
        }
    }

    /// A decode failure, with the body truncated for diagnostics.
    pub(crate) fn decode(
        expected: &'static str,
        body: &str,
        message: impl std::fmt::Display,
    ) -> Self {
        Self::Decode {
            expected,
            body: truncate(body, 2_048),
            message: message.to_string(),
        }
    }

    /// The HTTP status, when the error came from a response.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Api { status, .. } => Some(*status),
            Self::RateLimited { .. } => Some(StatusCode::TOO_MANY_REQUESTS),
            _ => None,
        }
    }

    /// True when the server or the local limiter refused this call.
    pub fn is_rate_limited(&self) -> bool {
        matches!(
            self,
            Self::RateLimitWouldBlock { .. } | Self::RateLimited { .. }
        )
    }

    /// True when the queue refused the work because it was shutting down.
    pub fn is_shutdown(&self) -> bool {
        matches!(self, Self::Shutdown | Self::QueueClosed)
    }

    /// True for any HTTP/transport failure that a later retry could fix.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Api { status, .. } => status.is_server_error(),
            Self::RateLimited { .. } => true,
            _ => false,
        }
    }
}

/// A value that failed local validation before any request was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {message} ({value})")]
pub struct InvalidValue {
    /// The field that failed.
    pub field: &'static str,
    /// What was wrong with it.
    pub message: &'static str,
    /// The offending value, rendered for diagnostics.
    pub value: String,
}

impl InvalidValue {
    /// Builds a validation error.
    pub fn new(field: &'static str, message: &'static str, value: impl Into<String>) -> Self {
        Self {
            field,
            message,
            value: value.into(),
        }
    }
}

impl From<InvalidValue> for Error {
    fn from(value: InvalidValue) -> Self {
        Self::Invalid(value.to_string())
    }
}

/// Truncates a body to `limit` bytes on a character boundary.
pub(crate) fn truncate(body: &str, limit: usize) -> String {
    if body.len() <= limit {
        return body.to_owned();
    }
    let mut end = limit;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &body[..end])
}
