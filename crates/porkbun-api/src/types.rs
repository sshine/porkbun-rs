//! Porkbun's wire types and the translation into [`DomainResult`].
//!
//! Only the fields the toolkit uses are typed. Everything else is ignored by
//! serde, which is deliberate: Porkbun's minor versions are additive, and a
//! new field must not make an old client fail to decode a response.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use porkbun_core::{
    DomainResult, DomainStatus, GtldList, Price, PriceSource, PriceTable, TldPrice,
};
use serde::{Deserialize, Serialize};

/// The bulk availability request body. Credentials travel in headers.
#[derive(Debug, Serialize)]
pub struct BulkRequest<'a> {
    /// Up to 25 names.
    pub domains: &'a [String],
}

/// A bulk availability response.
#[derive(Debug, Clone, Deserialize)]
pub struct BulkResponse {
    /// `SUCCESS` or `ERROR`.
    pub status: String,
    /// How many names were answered.
    #[serde(default)]
    pub checked: Option<u32>,
    /// Answered names, keyed by the name as sent.
    #[serde(default)]
    pub domains: BTreeMap<String, DomainAnswer>,
    /// Names the registry did not answer for. Neither available nor taken.
    #[serde(default)]
    pub unresolved: Vec<String>,
    /// Names that could not be checked, each with a reason.
    #[serde(default)]
    pub invalid: Vec<InvalidEntry>,
    /// The rate-limit state after this call.
    #[serde(default)]
    pub limits: Option<Limits>,
    /// Machine-readable error code, when `status` is `ERROR`.
    #[serde(default)]
    pub code: Option<String>,
    /// Human-readable error message, when `status` is `ERROR`.
    #[serde(default)]
    pub message: Option<String>,
}

/// One answered domain.
#[derive(Debug, Clone, Deserialize)]
pub struct DomainAnswer {
    /// `yes` or `no`.
    #[serde(default)]
    pub avail: String,
    /// Registration price as a decimal string.
    #[serde(default)]
    pub price: Option<String>,
    /// Non-promotional registration price.
    #[serde(default, rename = "regularPrice")]
    pub regular_price: Option<String>,
    /// Whether `price` is a first-year promotion.
    #[serde(default, rename = "firstYearPromo")]
    pub first_year_promo: Option<String>,
    /// Whether this is a premium name.
    #[serde(default)]
    pub premium: Option<String>,
    /// Registry minimum registration duration.
    #[serde(default, rename = "minDuration")]
    pub min_duration: Option<u32>,
    /// Renewal and transfer pricing.
    #[serde(default)]
    pub additional: Option<Additional>,
    /// True when the name is already in the caller's account.
    #[serde(default, rename = "inYourAccount")]
    pub in_your_account: Option<bool>,
    /// A link to the aftermarket search when someone else owns the name.
    #[serde(default, rename = "aftermarketSearch")]
    pub aftermarket_search: Option<String>,
    /// Extra context from the server.
    #[serde(default)]
    pub note: Option<String>,
    /// Languages an IDN registry accepts.
    #[serde(default, rename = "idnLanguages")]
    pub idn_languages: Vec<IdnLanguage>,
}

/// Renewal and transfer pricing attached to a check.
#[derive(Debug, Clone, Deserialize)]
pub struct Additional {
    /// Renewal price.
    #[serde(default)]
    pub renewal: Option<PriceQuote>,
    /// Transfer price.
    #[serde(default)]
    pub transfer: Option<PriceQuote>,
}

/// One price quote inside `additional`.
#[derive(Debug, Clone, Deserialize)]
pub struct PriceQuote {
    /// `registration`, `renewal` or `transfer`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// The promotional price.
    #[serde(default)]
    pub price: Option<String>,
    /// The regular price.
    #[serde(default, rename = "regularPrice")]
    pub regular_price: Option<String>,
}

/// An IDN language the registry accepts.
#[derive(Debug, Clone, Deserialize)]
pub struct IdnLanguage {
    /// Display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Code accepted by `/domain/create`.
    #[serde(default)]
    pub code: Option<String>,
}

/// The `limits` object, whose shape differs slightly between endpoints.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Limits {
    /// Window length in seconds.
    #[serde(default, rename = "TTL")]
    pub ttl: Option<i64>,
    /// Maximum checks in the window.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Checks used so far.
    #[serde(default)]
    pub used: Option<u32>,
    /// The unit the budget counts, when the endpoint names it.
    #[serde(default, rename = "countedIn")]
    pub counted_in: Option<String>,
    /// A human-readable summary.
    #[serde(default, rename = "naturalLanguage")]
    pub natural_language: Option<String>,
}

/// One `invalid` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct InvalidEntry {
    /// The name, when the server repeats it.
    #[serde(default)]
    pub domain: Option<String>,
    /// An alternate name field.
    #[serde(default)]
    pub name: Option<String>,
    /// Why it could not be checked.
    #[serde(default)]
    pub reason: Option<String>,
    /// A message, when the server uses that spelling.
    #[serde(default)]
    pub message: Option<String>,
    /// A machine-readable code.
    #[serde(default)]
    pub code: Option<String>,
    /// Anything else, kept so a diagnostic can show it.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl InvalidEntry {
    /// The name this entry refers to, if the server named one.
    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref().or(self.name.as_deref())
    }

    /// The most useful one-line reason.
    pub fn reason(&self) -> String {
        self.reason
            .clone()
            .or_else(|| self.message.clone())
            .or_else(|| self.code.clone())
            .or_else(|| {
                if self.extra.is_empty() {
                    None
                } else {
                    Some(
                        self.extra
                            .iter()
                            .map(|(key, value)| format!("{key}={value}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                }
            })
            .unwrap_or_else(|| "Porkbun did not check this name".to_owned())
    }
}

/// A single availability response.
#[derive(Debug, Clone, Deserialize)]
pub struct SingleCheckResponse {
    /// `SUCCESS` or `ERROR`.
    pub status: String,
    /// The answer.
    #[serde(default)]
    pub response: Option<DomainAnswer>,
    /// The rate-limit state after this call.
    #[serde(default)]
    pub limits: Option<Limits>,
    /// Seconds until the window resets.
    #[serde(default, rename = "ttlRemaining")]
    pub ttl_remaining: Option<i64>,
    /// Machine-readable error code.
    #[serde(default)]
    pub code: Option<String>,
    /// Human-readable error message.
    #[serde(default)]
    pub message: Option<String>,
}

/// The public pricing response.
#[derive(Debug, Clone, Deserialize)]
pub struct PricingResponse {
    /// `SUCCESS` or `ERROR`.
    pub status: String,
    /// Prices keyed by TLD.
    #[serde(default)]
    pub pricing: BTreeMap<String, PricingEntry>,
    /// TLDs in a filter that Porkbun does not sell.
    #[serde(default)]
    pub unsupported: Vec<String>,
    /// Machine-readable error code.
    #[serde(default)]
    pub code: Option<String>,
    /// Human-readable error message.
    #[serde(default)]
    pub message: Option<String>,
}

/// One TLD's public prices, as strings.
#[derive(Debug, Clone, Deserialize)]
pub struct PricingEntry {
    /// Registration price.
    #[serde(default)]
    pub registration: Option<String>,
    /// Renewal price.
    #[serde(default)]
    pub renewal: Option<String>,
    /// Transfer price.
    #[serde(default)]
    pub transfer: Option<String>,
    /// Porkbun's special-type marker.
    #[serde(default, rename = "specialType")]
    pub special_type: Option<String>,
}

/// A ping response, whose extra fields vary.
#[derive(Debug, Clone, Deserialize)]
pub struct PingResponse {
    /// `SUCCESS` or `ERROR`.
    pub status: String,
    /// Everything else the server sent.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl PingResponse {
    /// The public IP the server saw, under either spelling.
    pub fn ip(&self) -> Option<&str> {
        self.extra
            .get("yourIp")
            .or_else(|| self.extra.get("ip"))
            .and_then(serde_json::Value::as_str)
    }
}

/// An IP response.
#[derive(Debug, Clone, Deserialize)]
pub struct IpResponse {
    /// `SUCCESS` or `ERROR`.
    pub status: String,
    /// The public IP the server saw.
    #[serde(default, rename = "yourIp")]
    pub your_ip: Option<String>,
}

impl BulkResponse {
    /// Translates a response into one row per requested name, in the same
    /// order.
    ///
    /// `invalid`, `unresolved` and a missing entry are three distinct
    /// outcomes: invalid is a refusal, unresolved is "the registry did not
    /// answer", and missing is a protocol surprise. None of them is
    /// "unavailable".
    pub fn into_results(&self, requested: &[String], at: i64) -> Vec<DomainResult> {
        let mut invalid_by_name: HashMap<&str, &InvalidEntry> = HashMap::new();
        let mut unclaimed_invalid: Vec<&InvalidEntry> = Vec::new();
        for entry in &self.invalid {
            match entry.domain() {
                Some(name) => {
                    invalid_by_name.insert(name, entry);
                }
                None => unclaimed_invalid.push(entry),
            }
        }

        let mut missing: Vec<&String> = requested
            .iter()
            .filter(|domain| !self.domains.contains_key(*domain))
            .collect();

        requested
            .iter()
            .map(|domain| {
                let tld = tld_of(domain);
                if let Some(answer) = self.domains.get(domain) {
                    return answer.to_result(domain, &tld, at);
                }
                if let Some(entry) = invalid_by_name.get(domain.as_str()) {
                    return DomainResult::invalid(domain.clone(), tld.clone(), at, entry.reason());
                }
                let unresolved = self
                    .unresolved
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(domain));
                if unresolved {
                    return DomainResult::unknown(
                        domain.clone(),
                        tld.clone(),
                        at,
                        "the registry did not answer; retry",
                    );
                }
                // An invalid entry that named no domain is attributable when
                // there is exactly one unanswered name and one such entry.
                if missing.len() == 1 && unclaimed_invalid.len() == 1 {
                    let entry = unclaimed_invalid[0];
                    missing.clear();
                    return DomainResult::invalid(domain.clone(), tld.clone(), at, entry.reason());
                }
                DomainResult::unknown(
                    domain.clone(),
                    tld,
                    at,
                    "the bulk response did not mention this name",
                )
            })
            .collect()
    }
}

impl DomainAnswer {
    /// Translates one answer.
    pub fn to_result(&self, domain: &str, tld: &str, at: i64) -> DomainResult {
        let registration = self
            .price
            .as_deref()
            .and_then(|price| Price::parse(price).ok())
            .or_else(|| {
                self.regular_price
                    .as_deref()
                    .and_then(|price| Price::parse(price).ok())
            });
        let renewal = self
            .additional
            .as_ref()
            .and_then(|additional| additional.renewal.as_ref())
            .and_then(|quote| {
                quote
                    .price
                    .as_deref()
                    .and_then(|price| Price::parse(price).ok())
                    .or_else(|| {
                        quote
                            .regular_price
                            .as_deref()
                            .and_then(|price| Price::parse(price).ok())
                    })
            });

        let status = match self.avail.trim().to_ascii_lowercase().as_str() {
            "yes" => DomainStatus::Available,
            "no" => DomainStatus::Taken,
            other => {
                return DomainResult::unknown(
                    domain.to_owned(),
                    tld.to_owned(),
                    at,
                    format!("unexpected availability value {other:?}"),
                );
            }
        };

        let source = if registration.is_some() || renewal.is_some() {
            PriceSource::PorkbunCheck
        } else {
            PriceSource::None
        };
        let reason = if status == DomainStatus::Taken {
            self.note.clone()
        } else {
            None
        };

        DomainResult {
            domain: domain.to_owned(),
            tld: tld.to_owned(),
            status,
            registration,
            renewal,
            price_source: source,
            checked_at: at,
            reason,
        }
    }
}

impl PricingResponse {
    /// Converts the wire table to the shared type.
    pub fn into_table(self) -> PriceTable {
        let mut pricing = BTreeMap::new();
        for (tld, entry) in self.pricing {
            pricing.insert(
                tld.to_ascii_lowercase(),
                TldPrice {
                    registration: entry
                        .registration
                        .as_deref()
                        .and_then(|price| Price::parse(price).ok()),
                    renewal: entry
                        .renewal
                        .as_deref()
                        .and_then(|price| Price::parse(price).ok()),
                    transfer: entry
                        .transfer
                        .as_deref()
                        .and_then(|price| Price::parse(price).ok()),
                    special_type: entry.special_type,
                },
            );
        }
        PriceTable {
            pricing,
            unsupported: self.unsupported,
        }
    }
}

/// The longest known suffix of a domain.
///
/// The approved list is embedded in `porkbun-core`; if the domain ends in a
/// suffix it does not know, the last label is the best available answer. A
/// multi-label suffix such as `co.uk` is kept whole.
pub(crate) fn tld_of(domain: &str) -> String {
    static LIST: OnceLock<Option<GtldList>> = OnceLock::new();
    let list = LIST.get_or_init(|| GtldList::embedded().ok());
    if let Some(suffix) = list.as_ref().and_then(|list| list.suffix_of(domain)) {
        return suffix.to_owned();
    }
    domain
        .rsplit_once('.')
        .map(|(_, tld)| tld)
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    fn bulk(json: &str) -> BulkResponse {
        serde_json::from_str(json).expect("fixture parses")
    }

    #[test]
    fn translates_answered_invalid_and_unresolved_distinctly() {
        let response = bulk(
            r#"{
                "status": "SUCCESS",
                "domains": {
                    "coffee.com": {"avail": "yes", "price": "9.73",
                        "additional": {"renewal": {"price": "10.73"}}},
                    "coffee.dev": {"avail": "no", "price": "12.00"}
                },
                "invalid": [{"domain": "coffee.bad", "reason": "Unsupported TLD"}],
                "unresolved": ["coffee.io"],
                "limits": {"limit": 200, "TTL": 60, "countedIn": "domains"}
            }"#,
        );
        let requested = [
            "coffee.com".to_owned(),
            "coffee.dev".to_owned(),
            "coffee.bad".to_owned(),
            "coffee.io".to_owned(),
            "coffee.net".to_owned(),
        ];
        let rows = response.into_results(&requested, 42);
        assert_eq!(rows.len(), 5);

        assert_eq!(rows[0].status, DomainStatus::Available);
        assert_eq!(rows[0].registration.expect("price").cents(), 973);
        assert_eq!(rows[0].renewal.expect("renewal").cents(), 1073);
        assert_eq!(rows[0].price_source, PriceSource::PorkbunCheck);

        assert_eq!(rows[1].status, DomainStatus::Taken);
        assert_eq!(rows[2].status, DomainStatus::Invalid);
        assert_eq!(rows[2].reason.as_deref(), Some("Unsupported TLD"));
        assert_eq!(rows[3].status, DomainStatus::Unknown);
        assert!(
            rows[3]
                .reason
                .as_deref()
                .expect("reason")
                .contains("registry")
        );
        assert_eq!(rows[4].status, DomainStatus::Unknown);
        assert!(
            rows[4]
                .reason
                .as_deref()
                .expect("reason")
                .contains("did not mention")
        );
        assert_eq!(rows[0].checked_at, 42);
    }

    #[test]
    fn an_unnamed_invalid_entry_is_attributed_when_unambiguous() {
        let response = bulk(r#"{"status":"SUCCESS","invalid":[{"reason":"not a domain"}]}"#);
        let rows = response.into_results(&["coffee.nope".to_owned()], 1);
        assert_eq!(rows[0].status, DomainStatus::Invalid);
        assert_eq!(rows[0].reason.as_deref(), Some("not a domain"));
    }

    #[test]
    fn an_unnamed_invalid_entry_is_not_guessed_when_ambiguous() {
        let response = bulk(r#"{"status":"SUCCESS","invalid":[{"reason":"not a domain"}]}"#);
        let rows = response.into_results(&["coffee.a".to_owned(), "coffee.b".to_owned()], 1);
        assert!(rows.iter().all(|row| row.status == DomainStatus::Unknown));
    }

    #[test]
    fn a_multi_label_suffix_is_kept_whole() {
        let response = bulk(r#"{"status":"SUCCESS","domains":{"coffee.co.uk":{"avail":"yes"}}}"#);
        let rows = response.into_results(&["coffee.co.uk".to_owned()], 1);
        assert_eq!(rows[0].tld, "co.uk");
    }

    #[test]
    fn an_unexpected_availability_value_is_unknown_not_unavailable() {
        let response = bulk(r#"{"status":"SUCCESS","domains":{"coffee.com":{"avail":"maybe"}}}"#);
        let rows = response.into_results(&["coffee.com".to_owned()], 1);
        assert_eq!(rows[0].status, DomainStatus::Unknown);
    }

    #[test]
    fn pricing_translates_strings_into_cents() {
        let response: PricingResponse = serde_json::from_str(
            r#"{"status":"SUCCESS","pricing":{
                "com":{"registration":"9.73","renewal":"10.73","transfer":"9.73"},
                "dev":{"registration":"12.00","renewal":"12.00"}
            }}"#,
        )
        .expect("fixture parses");
        let table = response.into_table();
        let com = table.get(".COM").expect("com price");
        assert_eq!(com.registration.expect("registration").cents(), 973);
        assert_eq!(com.transfer.expect("transfer").cents(), 973);
    }
}
