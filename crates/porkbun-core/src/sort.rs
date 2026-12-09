//! Client-side sorting for the results table.
//!
//! Every mode sorts one already-fetched dataset. Nothing here calls the
//! network, which is what makes changing the sort free of Porkbun requests.
//!
//! The price modes share one shape: a name that can be bought and has a price
//! comes first, then names that are taken, then everything without a usable
//! price. Within the bottom two groups the suffix is the order, so a row that
//! cannot be sorted by money still lands somewhere predictable.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainResult, Price};

/// The table's sort orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    /// First-year price in five-dollar buckets, then the suffix.
    #[default]
    Buckets,
    /// TLD alphabetically, A to Z.
    GtldAsc,
    /// First-year price, cheapest first.
    RegistrationAsc,
    /// Renewal price, cheapest first.
    RenewalAsc,
}

impl SortMode {
    /// Every mode, in the order the control lists them.
    pub const ALL: [SortMode; 4] = [
        Self::Buckets,
        Self::GtldAsc,
        Self::RegistrationAsc,
        Self::RenewalAsc,
    ];

    /// The stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buckets => "buckets",
            Self::GtldAsc => "gtld_asc",
            Self::RegistrationAsc => "registration_asc",
            Self::RenewalAsc => "renewal_asc",
        }
    }

    /// The human label the control shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Buckets => "1st year, $5 buckets",
            Self::GtldAsc => "gTLD A–Z",
            Self::RegistrationAsc => "1st year: low to high",
            Self::RenewalAsc => "Renewal: low to high",
        }
    }
}

impl fmt::Display for SortMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SortMode {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == value)
            .ok_or(())
    }
}

/// Sorts results in place.
pub fn sort_results(results: &mut [DomainResult], mode: SortMode) {
    results.sort_by(|a, b| compare(a, b, mode));
}

fn compare(a: &DomainResult, b: &DomainResult, mode: SortMode) -> Ordering {
    let by_tld = a.tld.cmp(&b.tld).then_with(|| a.domain.cmp(&b.domain));
    match mode {
        SortMode::GtldAsc => by_tld,
        SortMode::Buckets => class(a)
            .cmp(&class(b))
            .then_with(|| bucket(a.registration).cmp(&bucket(b.registration)))
            .then(by_tld),
        SortMode::RegistrationAsc => class(a)
            .cmp(&class(b))
            .then_with(|| price_order(a.registration, b.registration))
            .then(by_tld),
        SortMode::RenewalAsc => class(a)
            .cmp(&class(b))
            .then_with(|| price_order(a.renewal, b.renewal))
            .then(by_tld),
    }
}

/// Where a row belongs relative to the money-sorted block.
///
/// `0` is buyable with a price, `1` is taken, `2` is anything without a price
/// that can be sorted. Taken rows come above the unpriced ones but below every
/// row the user can actually buy.
fn class(row: &DomainResult) -> u8 {
    use crate::DomainStatus;
    match row.status {
        DomainStatus::Available if row.registration.is_some() => 0,
        DomainStatus::Taken => 1,
        _ => 2,
    }
}

/// The five-dollar bucket a first-year price falls in, counting up.
///
/// `$0.00` is bucket 0, `$0.01` to `$5.00` is bucket 1, and so on, matching
/// the `$0–5`, `$5–10` labels the filter uses.
fn bucket(price: Option<Price>) -> u64 {
    price.map_or(u64::MAX, |price| price.cents().div_ceil(500))
}

/// Compares optional prices, cheapest first, with `None` last.
fn price_order(a: Option<Price>, b: Option<Price>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;
    use crate::{DomainStatus, PriceSource};

    fn row(
        tld: &str,
        status: DomainStatus,
        registration: Option<&str>,
        renewal: Option<&str>,
    ) -> DomainResult {
        DomainResult {
            domain: format!("coffee.{tld}"),
            tld: tld.to_owned(),
            status,
            registration: registration.map(|p| Price::parse(p).expect("price")),
            renewal: renewal.map(|p| Price::parse(p).expect("price")),
            price_source: PriceSource::PorkbunCheck,
            checked_at: 0,
            reason: None,
        }
    }

    fn tlds(results: &[DomainResult]) -> Vec<&str> {
        results.iter().map(|row| row.tld.as_str()).collect()
    }

    #[test]
    fn buckets_group_by_five_dollars_then_alphabetically() {
        let mut rows = vec![
            row("io", DomainStatus::Available, Some("41.00"), Some("41.00")),
            row("dev", DomainStatus::Available, Some("12.00"), Some("12.00")),
            row("app", DomainStatus::Available, Some("10.00"), Some("10.00")),
            row("com", DomainStatus::Available, Some("9.73"), Some("9.73")),
            row("net", DomainStatus::Available, Some("11.00"), Some("11.00")),
            row("xyz", DomainStatus::Available, Some("15.00"), Some("15.00")),
        ];
        sort_results(&mut rows, SortMode::Buckets);
        // $9.73 and $10.00 share the $5–10 bucket; $11–15 share $10–15.
        assert_eq!(tlds(&rows), ["app", "com", "dev", "net", "xyz", "io"]);
    }

    #[test]
    fn taken_sits_above_unpriced_but_both_end_the_table() {
        let mut rows = vec![
            row("zzz", DomainStatus::Invalid, None, None),
            row("taken", DomainStatus::Taken, None, None),
            row("com", DomainStatus::Available, Some("9.73"), Some("9.73")),
            row(
                "actually-taken",
                DomainStatus::Taken,
                Some("5.00"),
                Some("6.00"),
            ),
            row("io", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::Buckets);
        assert_eq!(tlds(&rows), ["com", "actually-taken", "taken", "io", "zzz"]);
    }

    #[test]
    fn alphabetical_is_pure_a_to_z() {
        let mut rows = vec![
            row("dev", DomainStatus::Available, None, None),
            row("app", DomainStatus::Taken, None, None),
            row("com", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::GtldAsc);
        assert_eq!(tlds(&rows), ["app", "com", "dev"]);
    }

    #[test]
    fn price_modes_are_cheapest_first_and_keep_unpriced_last() {
        let mut rows = vec![
            row("dev", DomainStatus::Available, Some("12.00"), Some("9.00")),
            row("app", DomainStatus::Available, Some("10.00"), Some("11.00")),
            row("com", DomainStatus::Available, Some("9.00"), Some("12.00")),
            row("io", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::RegistrationAsc);
        assert_eq!(tlds(&rows), ["com", "app", "dev", "io"]);

        sort_results(&mut rows, SortMode::RenewalAsc);
        assert_eq!(tlds(&rows), ["dev", "app", "com", "io"]);
    }

    #[test]
    fn sort_mode_round_trips_through_its_wire_name() {
        for mode in SortMode::ALL {
            assert_eq!(mode.as_str().parse::<SortMode>(), Ok(mode));
        }
        assert!("cheapest".parse::<SortMode>().is_err());
    }
}
