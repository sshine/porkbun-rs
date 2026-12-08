//! The JSON shapes the web service returns.

use porkbun_core::DomainResult;
use serde::{Deserialize, Serialize};

/// `GET /api/gtlds`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Gtlds {
    /// The approved TLDs.
    #[serde(default)]
    pub tlds: Vec<String>,
}

/// `POST /api/lookup` and `GET /api/lookup/{id}`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct JobView {
    /// Opaque job id.
    #[serde(default)]
    pub id: String,
    /// The base label.
    #[serde(default)]
    pub base: String,
    /// `queued`, `running`, `done` or `failed`.
    #[serde(default)]
    pub state: String,
    /// How many candidates the job has.
    #[serde(default)]
    pub total: usize,
    /// How many have results.
    #[serde(default)]
    pub completed: usize,
    /// Why the job failed.
    #[serde(default)]
    pub error: Option<String>,
    /// The results produced so far.
    #[serde(default)]
    pub results: Vec<DomainResult>,
}

impl JobView {
    /// True once no further poll can change the job.
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed")
    }

    /// True while the daemon may still add results.
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }
}
