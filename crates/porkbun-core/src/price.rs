//! USD prices, kept as integer cents.
//!
//! Porkbun returns prices as decimal strings (`"9.73"`). Floating point is the
//! wrong representation for money, and a `Decimal` crate is more than this
//! needs, so a price is a `u64` of cents with a parser that rejects rather than
//! rounds. Comparison and sorting are then exact.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A USD amount in cents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Price {
    cents: u64,
}

impl Price {
    /// A price from whole cents.
    pub const fn from_cents(cents: u64) -> Self {
        Self { cents }
    }

    /// The amount in cents.
    pub const fn cents(self) -> u64 {
        self.cents
    }

    /// The amount in whole dollars and cents, without a currency symbol.
    ///
    /// Always two decimal places: `9.70`, not `9.7`, so a table of prices
    /// lines up and a round-trip through this string is lossless.
    pub fn as_decimal_string(self) -> String {
        format!("{}.{:02}", self.cents / 100, self.cents % 100)
    }

    /// Parses Porkbun's decimal price strings.
    ///
    /// Accepts an optional `$`, thousands separators, and one or two decimal
    /// places. More than two significant decimals is an error, not a silent
    /// rounding: a price the client cannot represent exactly should not be
    /// shown as if it were.
    pub fn parse(input: &str) -> Result<Self, PriceError> {
        let original = input;
        let trimmed = input.trim();
        let trimmed = trimmed.strip_prefix('$').unwrap_or(trimmed).trim();
        let trimmed = trimmed.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(PriceError::Empty);
        }

        let (whole, fraction) = match trimmed.split_once('.') {
            Some((whole, fraction)) => (whole, fraction),
            None => (trimmed, ""),
        };

        let whole = whole.replace(',', "");
        if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PriceError::Invalid(original.to_owned()));
        }
        if !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PriceError::Invalid(original.to_owned()));
        }
        if fraction.len() > 2 {
            // Trailing zeros are exact; anything else is a third decimal.
            if fraction[2..].bytes().any(|b| b != b'0') {
                return Err(PriceError::TooPrecise(original.to_owned()));
            }
        }

        let whole: u64 = whole
            .parse()
            .map_err(|_| PriceError::Overflow(original.to_owned()))?;
        let mut fraction = fraction.to_owned();
        fraction.truncate(2);
        while fraction.len() < 2 {
            fraction.push('0');
        }
        let fraction: u64 = fraction
            .parse()
            .map_err(|_| PriceError::Invalid(original.to_owned()))?;

        let cents = whole
            .checked_mul(100)
            .and_then(|value| value.checked_add(fraction))
            .ok_or_else(|| PriceError::Overflow(original.to_owned()))?;
        Ok(Self { cents })
    }
}

impl FromStr for Price {
    type Err = PriceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${}", self.as_decimal_string())
    }
}

impl Serialize for Price {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_decimal_string())
    }
}

impl<'de> Deserialize<'de> for Price {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PriceVisitor;

        impl Visitor<'_> for PriceVisitor {
            type Value = Price;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a decimal price such as \"9.73\"")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Price::parse(value).map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(Price::from_cents(value))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                let value = u64::try_from(value).map_err(E::custom)?;
                Ok(Price::from_cents(value))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                if !value.is_finite() || value < 0.0 {
                    return Err(E::custom("a price must be finite and non-negative"));
                }
                let cents = (value * 100.0).round();
                if cents > u64::MAX as f64 {
                    return Err(E::custom("a price is too large"));
                }
                Ok(Price::from_cents(cents as u64))
            }
        }

        deserializer.deserialize_any(PriceVisitor)
    }
}

/// Why a price string could not be represented exactly.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum PriceError {
    /// The string was empty after trimming.
    #[error("price is empty")]
    Empty,
    /// The string was not a decimal amount.
    #[error("price is not a decimal amount: {0}")]
    Invalid(String),
    /// The amount has more than two significant decimal places.
    #[error("price has more than two decimal places: {0}")]
    TooPrecise(String),
    /// The amount does not fit in `u64` cents.
    #[error("price is too large: {0}")]
    Overflow(String),
}

/// One TLD's public prices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TldPrice {
    /// First-year registration price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<Price>,
    /// Renewal price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal: Option<Price>,
    /// Transfer price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<Price>,
    /// Porkbun's special-type marker, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_type: Option<String>,
}

/// The public price table, keyed by TLD without a leading dot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceTable {
    /// Prices by lowercase TLD.
    pub pricing: BTreeMap<String, TldPrice>,
    /// TLDs in a filter that Porkbun does not sell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported: Vec<String>,
}

impl PriceTable {
    /// The price entry for a TLD, accepting a leading dot and any case.
    pub fn get(&self, tld: &str) -> Option<&TldPrice> {
        let key = tld.trim_start_matches('.').to_ascii_lowercase();
        self.pricing.get(&key)
    }

    /// True when no TLD has a price.
    pub fn is_empty(&self) -> bool {
        self.pricing.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn parses_the_shapes_porkbun_sends() {
        assert_eq!(Price::parse("9.73").expect("price").cents(), 973);
        assert_eq!(Price::parse("9.7").expect("price").cents(), 970);
        assert_eq!(Price::parse("9").expect("price").cents(), 900);
        assert_eq!(Price::parse("$9.73").expect("price").cents(), 973);
        assert_eq!(Price::parse("1,234.50").expect("price").cents(), 123_450);
        assert_eq!(Price::parse("9.730").expect("price").cents(), 973);
        assert_eq!(Price::parse("0.00").expect("price").cents(), 0);
    }

    #[test]
    fn rejects_what_it_cannot_represent_exactly() {
        assert_eq!(Price::parse(""), Err(PriceError::Empty));
        assert!(matches!(
            Price::parse("9.731"),
            Err(PriceError::TooPrecise(_))
        ));
        assert!(matches!(Price::parse("N/A"), Err(PriceError::Invalid(_))));
        assert!(matches!(Price::parse("-1.00"), Err(PriceError::Invalid(_))));
        assert!(matches!(
            Price::parse("999999999999999999999.00"),
            Err(PriceError::Overflow(_))
        ));
    }

    #[test]
    fn display_and_serialization_are_two_decimals() {
        let price = Price::parse("9.7").expect("price");
        assert_eq!(price.as_decimal_string(), "9.70");
        assert_eq!(price.to_string(), "$9.70");
        assert_eq!(
            serde_json::to_string(&price).expect("serialize"),
            "\"9.70\""
        );
        let round_trip: Price = serde_json::from_str("\"9.70\"").expect("deserialize");
        assert_eq!(round_trip, price);
    }

    #[test]
    fn ordering_is_numeric_not_lexicographic() {
        let mut prices = [
            Price::parse("10.00").expect("price"),
            Price::parse("9.73").expect("price"),
            Price::parse("100.00").expect("price"),
        ];
        prices.sort();
        assert_eq!(
            prices,
            [
                Price::parse("9.73").expect("price"),
                Price::parse("10.00").expect("price"),
                Price::parse("100.00").expect("price"),
            ]
        );
    }
}
