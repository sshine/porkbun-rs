//! The result model: what a lookup says about one domain, and where the
//! answer came from.

use serde::{Deserialize, Serialize};

use crate::Price;

/// What the pipeline concluded about one domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainStatus {
    /// Porkbun says the name can be registered.
    Available,
    /// The name is registered, whether by NS delegation or by Porkbun.
    Taken,
    /// Neither available nor taken: a timeout, SERVFAIL, or a registry that
    /// did not answer. Never render this as unavailable.
    Unknown,
    /// Porkbun refused to check the name itself, with a reason.
    Invalid,
}

impl DomainStatus {
    /// The order the default table uses: available first, then the states
    /// that need a human, then taken.
    pub fn rank(self) -> u8 {
        match self {
            Self::Available => 0,
            Self::Unknown => 1,
            Self::Invalid => 2,
            Self::Taken => 3,
        }
    }

    /// A stable lowercase name for JSON, URLs and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Taken => "taken",
            Self::Unknown => "unknown",
            Self::Invalid => "invalid",
        }
    }

    /// True only for the state that means "you can register this".
    pub fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Where a price came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    /// The authenticated `checkDomain` answer.
    PorkbunCheck,
    /// The public `pricing/get` table, used when the check omitted a price.
    PricingTable,
    /// No Porkbun call happened: NS delegation already proved the name taken.
    NsDelegation,
    /// No price is known.
    None,
}

impl PriceSource {
    /// A stable lowercase name for JSON, URLs and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PorkbunCheck => "porkbun_check",
            Self::PricingTable => "pricing_table",
            Self::NsDelegation => "ns_delegation",
            Self::None => "none",
        }
    }
}

/// One domain's persisted result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainResult {
    /// The fully qualified name, lowercase without a trailing dot.
    pub domain: String,
    /// The TLD without a leading dot.
    pub tld: String,
    /// Available, taken, unknown or invalid.
    pub status: DomainStatus,
    /// First-year registration price, when known.
    pub registration: Option<Price>,
    /// Renewal price, when known.
    pub renewal: Option<Price>,
    /// Where the prices came from.
    pub price_source: PriceSource,
    /// When the pipeline produced this row, in Unix seconds.
    pub checked_at: i64,
    /// The reason attached to an unknown or invalid row.
    pub reason: Option<String>,
}

impl DomainResult {
    /// A row for a name Porkbun says is available.
    pub fn available(domain: impl Into<String>, tld: impl Into<String>, at: i64) -> Self {
        Self {
            domain: domain.into(),
            tld: tld.into(),
            status: DomainStatus::Available,
            registration: None,
            renewal: None,
            price_source: PriceSource::None,
            checked_at: at,
            reason: None,
        }
    }

    /// A row for a name that is registered.
    pub fn taken(domain: impl Into<String>, tld: impl Into<String>, at: i64) -> Self {
        Self {
            status: DomainStatus::Taken,
            ..Self::available(domain, tld, at)
        }
    }

    /// A row for a name the pipeline could not classify.
    pub fn unknown(
        domain: impl Into<String>,
        tld: impl Into<String>,
        at: i64,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            status: DomainStatus::Unknown,
            reason: Some(reason.into()),
            ..Self::available(domain, tld, at)
        }
    }

    /// A row for a name Porkbun refused to check.
    pub fn invalid(
        domain: impl Into<String>,
        tld: impl Into<String>,
        at: i64,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            status: DomainStatus::Invalid,
            reason: Some(reason.into()),
            ..Self::available(domain, tld, at)
        }
    }

    /// A row for a name whose delegation the NS pre-filter already proved.
    pub fn delegated(domain: impl Into<String>, tld: impl Into<String>, at: i64) -> Self {
        Self {
            status: DomainStatus::Taken,
            price_source: PriceSource::NsDelegation,
            reason: Some("has NS records, so already delegated".to_owned()),
            ..Self::available(domain, tld, at)
        }
    }

    /// Adds prices and records where they came from.
    pub fn with_prices(
        mut self,
        registration: Option<Price>,
        renewal: Option<Price>,
        source: PriceSource,
    ) -> Self {
        self.registration = registration;
        self.renewal = renewal;
        self.price_source = source;
        self
    }

    /// True when this row is available.
    pub fn is_available(&self) -> bool {
        self.status.is_available()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn a_delegated_name_is_taken_and_says_why() {
        let row = DomainResult::delegated("coffee.dev", "dev", 1);
        assert_eq!(row.status, DomainStatus::Taken);
        assert_eq!(row.price_source, PriceSource::NsDelegation);
        assert!(row.reason.is_some());
    }

    #[test]
    fn status_serializes_as_the_frontend_expects() {
        assert_eq!(
            serde_json::to_string(&DomainStatus::Available).expect("json"),
            "\"available\""
        );
        assert_eq!(
            serde_json::to_string(&PriceSource::PricingTable).expect("json"),
            "\"pricing_table\""
        );
    }
}
