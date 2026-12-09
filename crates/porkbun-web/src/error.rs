//! Startup and HTTP API errors.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use porkbun_core::GtldError;
use serde_json::json;

use crate::daemon::DaemonError;

/// Anything that can stop the web service from starting.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    /// The suffix pool could not be loaded.
    #[error("could not load the TLD pool")]
    Pool(#[from] porkbun_core::PoolError),
    /// The gTLD list could not be loaded.
    #[error("could not load the gTLD list")]
    Gtld(#[from] GtldError),
    /// The daemon URL is invalid.
    #[error("invalid daemon URL")]
    Daemon(#[from] DaemonError),
    /// The static root does not exist.
    #[error("{path} is not a directory; the frontend bundle is missing")]
    StaticRoot {
        /// The path that was checked.
        path: String,
    },
    /// A socket could not be bound.
    #[error("{context}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The HTTP server failed.
    #[error("the HTTP server failed")]
    Serve(#[source] std::io::Error),
}

/// A JSON error response.
#[derive(Debug)]
pub struct ApiError {
    /// HTTP status.
    pub status: StatusCode,
    /// A user-safe message.
    pub message: String,
}

impl ApiError {
    /// A bad request.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    /// A missing job.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    /// The daemon is unavailable or answered unexpectedly.
    pub fn upstream(error: DaemonError) -> Self {
        let status = match &error {
            DaemonError::Status { status, .. } if status.is_client_error() => *status,
            _ => StatusCode::BAD_GATEWAY,
        };
        tracing::warn!(error = %error, "daemon request failed");
        Self {
            status,
            message: match error {
                DaemonError::Status { message, .. } => message,
                other => other.to_string(),
            },
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}
