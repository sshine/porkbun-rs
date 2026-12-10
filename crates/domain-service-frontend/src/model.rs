//! The JSON shapes the web service returns.

use porkbun_core::DomainResult;
use serde::Deserialize;

/// `GET /api/tlds`, the pool a search may choose from.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Tlds {
    /// The suffixes and their prices.
    #[serde(default)]
    pub tlds: Vec<TldPrice>,
}

/// One pool entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct TldPrice {
    /// The suffix, without a leading dot.
    #[serde(default)]
    pub tld: String,
    /// First-year registration price, as Porkbun's decimal string.
    #[serde(default)]
    pub registration: Option<String>,
    /// Renewal price, as Porkbun's decimal string.
    #[serde(default)]
    pub renewal: Option<String>,
}

impl TldPrice {
    /// The first-year price in cents.
    pub fn registration_cents(&self) -> Option<u64> {
        self.registration.as_deref().and_then(cents)
    }

    /// The renewal price in cents.
    pub fn renewal_cents(&self) -> Option<u64> {
        self.renewal.as_deref().and_then(cents)
    }
}

/// `POST /api/share` and `GET /api/share/{id}`, the parameters behind a link.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SharedQuery {
    /// The opaque id in the link.
    #[serde(default)]
    pub id: String,
    /// The base label.
    #[serde(default)]
    pub base: String,
    /// The selected suffixes.
    #[serde(default)]
    pub tlds: Vec<String>,
    /// The first-year slider position, 0–1000.
    #[serde(default)]
    pub first_pos: u16,
    /// The renewal slider position, 0–1000.
    #[serde(default)]
    pub renew_pos: u16,
}

/// Parses a decimal price string into cents, or `None` when it is not one.
fn cents(input: &str) -> Option<u64> {
    let trimmed = input.trim().trim_start_matches('$');
    let (whole, fraction) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    let whole: u64 = whole.parse().ok()?;
    let mut fraction = fraction.to_owned();
    fraction.truncate(2);
    while fraction.len() < 2 {
        fraction.push('0');
    }
    let fraction: u64 = fraction.parse().ok()?;
    whole.checked_mul(100)?.checked_add(fraction)
}

/// `POST /api/lookup` and `GET /api/lookup/{id}`.
#[derive(Debug, Clone, Default, Deserialize)]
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
    /// How many the daemon has not started on.
    #[serde(default)]
    pub queued: usize,
    /// How many are on the wire at Porkbun.
    #[serde(default)]
    pub running: usize,
    /// The suffixes this job was submitted with.
    #[serde(default)]
    pub tlds: Vec<String>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_parse_into_cents() {
        let price = TldPrice {
            tld: "com".to_owned(),
            registration: Some("$11.81".to_owned()),
            renewal: Some("9.7".to_owned()),
        };
        assert_eq!(price.registration_cents(), Some(1181));
        assert_eq!(price.renewal_cents(), Some(970));
        assert_eq!(TldPrice::default().registration_cents(), None);
    }
}
