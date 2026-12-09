//! Startup and HTTP API errors.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use porkbun_core::GtldError;
use serde_json::json;

use crate::pipeline::PipelineError;
use crate::store::StoreError;

/// Anything that can stop the daemon from starting.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    /// The daemon cannot check availability without credentials.
    #[error("PORKBUN_API_KEY and PORKBUN_SECRET_API_KEY are required")]
    MissingCredentials,
    /// The gTLD list could not be loaded.
    #[error("could not load the gTLD list")]
    Gtld(#[from] GtldError),
    /// The database could not be opened.
    #[error("could not open the database")]
    Store(#[from] StoreError),
    /// The API client could not be built.
    #[error("could not build the API client")]
    Api(#[from] porkbun_api::Error),
    /// A rate limit setting is invalid.
    #[error("invalid rate limit: {0}")]
    RateLimit(String),
    /// A path or socket setup failed.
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

impl From<PipelineError> for StartupError {
    fn from(error: PipelineError) -> Self {
        Self::Api(porkbun_api::Error::Invalid(error.to_string()))
    }
}

/// A JSON error response.
#[derive(Debug)]
pub struct ApiError {
    /// HTTP status.
    pub status: StatusCode,
    /// A user-safe message. Never contains a credential.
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

    /// A storage failure, reported without leaking SQL.
    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal error".to_owned(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}
