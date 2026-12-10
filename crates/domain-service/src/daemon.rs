//! The web service's client for the daemon.
//!
//! The daemon is the only process that talks to Porkbun, so the web service
//! never needs a copy of the API credentials. It forwards a lookup and polls
//! the daemon's job.

use reqwest::StatusCode;
use serde_json::Value;
use url::Url;

/// A failure talking to the daemon.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The daemon could not be reached.
    #[error("the lookup daemon is unreachable")]
    Unreachable(#[source] reqwest::Error),
    /// The daemon answered with an unexpected status.
    #[error("the lookup daemon answered HTTP {status}: {message}")]
    Status {
        /// The status.
        status: StatusCode,
        /// The daemon's error message, when it sent one.
        message: String,
    },
    /// A URL could not be built.
    #[error("invalid daemon URL: {0}")]
    Url(String),
    /// The daemon's JSON could not be decoded.
    #[error("the lookup daemon sent invalid JSON")]
    Decode(#[source] reqwest::Error),
}

/// A cheap-to-clone daemon client.
#[derive(Clone)]
pub struct DaemonClient {
    http: reqwest::Client,
    base: Url,
}

impl DaemonClient {
    /// Builds a client for `base`, adding a trailing slash if needed.
    pub fn new(base: impl AsRef<str>) -> Result<Self, DaemonError> {
        let base = base.as_ref().trim_end_matches('/');
        let base =
            Url::parse(&format!("{base}/")).map_err(|error| DaemonError::Url(error.to_string()))?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(DaemonError::Unreachable)?;
        Ok(Self { http, base })
    }

    /// Submits an interactive lookup.
    pub async fn create_job(&self, base: &str, tlds: &[String]) -> Result<Value, DaemonError> {
        let response = self
            .http
            .post(
                self.base
                    .join("v1/jobs")
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .json(&serde_json::json!({
                "base": base,
                "priority": "interactive",
                "tlds": tlds,
            }))
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        self.json(response).await
    }

    /// Reads a job and its results. `None` is a 404.
    pub async fn get_job(&self, id: &str) -> Result<Option<Value>, DaemonError> {
        let response = self
            .http
            .get(
                self.base
                    .join(&format!("v1/jobs/{id}"))
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.json(response).await.map(Some)
    }

    /// Saves the parameters behind a share link.
    pub async fn create_share(
        &self,
        base: &str,
        tlds: &[String],
        first_pos: u16,
        renew_pos: u16,
    ) -> Result<Value, DaemonError> {
        let response = self
            .http
            .post(
                self.base
                    .join("v1/shares")
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .json(&serde_json::json!({
                "base": base,
                "tlds": tlds,
                "first_pos": first_pos,
                "renew_pos": renew_pos,
            }))
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        self.json(response).await
    }

    /// Reads a saved share. `None` is a 404.
    pub async fn get_share(&self, id: &str) -> Result<Option<Value>, DaemonError> {
        let response = self
            .http
            .get(
                self.base
                    .join(&format!("v1/shares/{id}"))
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.json(response).await.map(Some)
    }

    /// The daemon's queue, rate-limit and NS counters.
    pub async fn get_queue(&self) -> Result<Value, DaemonError> {
        let response = self
            .http
            .get(
                self.base
                    .join("v1/queue")
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        self.json(response).await
    }

    /// Proxies the daemon's Prometheus metrics.
    pub async fn metrics(&self) -> Result<String, DaemonError> {
        let response = self
            .http
            .get(
                self.base
                    .join("metrics")
                    .map_err(|error| DaemonError::Url(error.to_string()))?,
            )
            .send()
            .await
            .map_err(DaemonError::Unreachable)?;
        let status = response.status();
        let text = response.text().await.map_err(DaemonError::Unreachable)?;
        if !status.is_success() {
            return Err(DaemonError::Status {
                status,
                message: text,
            });
        }
        Ok(text)
    }

    /// The daemon's liveness.
    pub async fn healthy(&self) -> bool {
        let Ok(url) = self.base.join("healthz") else {
            return false;
        };
        match self.http.get(url).send().await {
            Ok(response) => response.status().is_success(),
            Err(_) => false,
        }
    }

    async fn json(&self, response: reqwest::Response) -> Result<Value, DaemonError> {
        let status = response.status();
        if !status.is_success() {
            let message = response
                .text()
                .await
                .unwrap_or_else(|_| "the daemon sent no body".to_owned());
            return Err(DaemonError::Status { status, message });
        }
        response.json().await.map_err(DaemonError::Decode)
    }
}
