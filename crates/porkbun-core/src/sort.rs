//! Client-side sorting for the results table.
//!
//! Every mode sorts one already-fetched dataset. Nothing here calls the
//! network, which is what makes changing the sort free of Porkbun requests.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainResult, Price};

/// The table's sort orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    /// Available first, then cheapest registration price, then TLD.
    #[default]
    Default,
    /// TLD alphabetically, A to Z.
    GtldAsc,
    /// TLD alphabetically, Z to A.
    GtldDesc,
    /// Registration price, cheapest first.
    RegistrationAsc,
    /// Registration price, most expensive first.
    RegistrationDesc,
    /// Renewal price, cheapest first.
    RenewalAsc,
    /// Renewal price, most expensive first.
    RenewalDesc,
    /// Availability only: status, then TLD, ignoring prices.
    AvailabilityOnly,
}

impl SortMode {
    /// Every mode, in the order the control lists them.
    pub const ALL: [SortMode; 8] = [
        Self::Default,
        Self::GtldAsc,
        Self::GtldDesc,
        Self::RegistrationAsc,
        Self::RegistrationDesc,
        Self::RenewalAsc,
        Self::RenewalDesc,
        Self::AvailabilityOnly,
    ];

    /// The stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::GtldAsc => "gtld_asc",
            Self::GtldDesc => "gtld_desc",
            Self::RegistrationAsc => "registration_asc",
            Self::RegistrationDesc => "registration_desc",
            Self::RenewalAsc => "renewal_asc",
            Self::RenewalDesc => "renewal_desc",
            Self::AvailabilityOnly => "availability_only",
        }
    }

    /// The human label the control shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Best first",
            Self::GtldAsc => "gTLD A–Z",
            Self::GtldDesc => "gTLD Z–A",
            Self::RegistrationAsc => "Registration: low to high",
            Self::RegistrationDesc => "Registration: high to low",
            Self::RenewalAsc => "Renewal: low to high",
            Self::RenewalDesc => "Renewal: high to low",
            Self::AvailabilityOnly => "Availability only",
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
    let by_status = a.status.rank().cmp(&b.status.rank());
    let by_tld = a.tld.cmp(&b.tld).then_with(|| a.domain.cmp(&b.domain));
    let by_registration = price_order(a.registration, b.registration, false);
    let by_renewal = price_order(a.renewal, b.renewal, false);

    let ordering = match mode {
        SortMode::Default => by_status.then(by_registration).then(by_tld),
        SortMode::AvailabilityOnly => by_status.then(by_tld),
        SortMode::GtldAsc => by_tld,
        SortMode::GtldDesc => b.tld.cmp(&a.tld).then_with(|| b.domain.cmp(&a.domain)),
        SortMode::RegistrationAsc => by_registration.then(by_status).then(by_tld),
        SortMode::RegistrationDesc => price_order(a.registration, b.registration, true)
            .then(by_status)
            .then(by_tld),
        SortMode::RenewalAsc => by_renewal.then(by_status).then(by_tld),
        SortMode::RenewalDesc => price_order(a.renewal, b.renewal, true)
            .then(by_status)
            .then(by_tld),
    };

    // `sort_by` needs a total order. The tie-break on the full name makes two
    // rows with the same TLD and status deterministic, which matters because
    // the table is rendered from this order.
    if ordering == Ordering::Equal {
        a.domain.cmp(&b.domain)
    } else {
        ordering
    }
}

/// Compares optional prices. `None` sorts last in both directions: a row with
/// no known price is not "cheapest".
fn price_order(a: Option<Price>, b: Option<Price>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            if descending {
                b.cmp(&a)
            } else {
                a.cmp(&b)
            }
        }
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
    fn default_puts_available_first_then_cheapest() {
        let mut rows = vec![
            row("com", DomainStatus::Taken, Some("9.00"), Some("9.00")),
            row("dev", DomainStatus::Available, Some("12.00"), Some("12.00")),
            row("app", DomainStatus::Available, Some("10.00"), Some("10.00")),
            row("io", DomainStatus::Unknown, None, None),
            row("net", DomainStatus::Invalid, None, None),
        ];
        sort_results(&mut rows, SortMode::Default);
        assert_eq!(tlds(&rows), ["app", "dev", "io", "net", "com"]);
    }

    #[test]
    fn gtld_modes_are_alphabetical_both_ways() {
        let mut rows = vec![
            row("dev", DomainStatus::Available, None, None),
            row("app", DomainStatus::Taken, None, None),
            row("com", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::GtldAsc);
        assert_eq!(tlds(&rows), ["app", "com", "dev"]);
        sort_results(&mut rows, SortMode::GtldDesc);
        assert_eq!(tlds(&rows), ["dev", "com", "app"]);
    }

    #[test]
    fn price_modes_put_unknown_last_in_both_directions() {
        let mut rows = vec![
            row("com", DomainStatus::Taken, Some("9.00"), Some("9.00")),
            row("dev", DomainStatus::Available, Some("12.00"), Some("12.00")),
            row("app", DomainStatus::Available, Some("10.00"), Some("10.00")),
            row("io", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::RegistrationAsc);
        assert_eq!(tlds(&rows), ["com", "app", "dev", "io"]);
        sort_results(&mut rows, SortMode::RegistrationDesc);
        assert_eq!(tlds(&rows), ["dev", "app", "com", "io"]);

        sort_results(&mut rows, SortMode::RenewalAsc);
        assert_eq!(tlds(&rows), ["com", "app", "dev", "io"]);
        sort_results(&mut rows, SortMode::RenewalDesc);
        assert_eq!(tlds(&rows), ["dev", "app", "com", "io"]);
    }

    #[test]
    fn availability_only_ignores_price() {
        let mut rows = vec![
            row("dev", DomainStatus::Taken, Some("1.00"), None),
            row("com", DomainStatus::Available, Some("99.00"), None),
            row("app", DomainStatus::Unknown, None, None),
        ];
        sort_results(&mut rows, SortMode::AvailabilityOnly);
        assert_eq!(tlds(&rows), ["com", "app", "dev"]);
    }

    #[test]
    fn sort_mode_round_trips_through_its_wire_name() {
        for mode in SortMode::ALL {
            assert_eq!(mode.as_str().parse::<SortMode>(), Ok(mode));
        }
        assert!("cheapest".parse::<SortMode>().is_err());
    }
}
