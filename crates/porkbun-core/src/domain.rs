//! Domain names and the base name a lookup starts from.
//!
//! The web form takes one label (`coffee`), never a full domain, and the
//! server crosses it with the pre-approved TLD list. Keeping that distinction
//! in the type system is what stops a request from smuggling in a TLD the
//! frontend may not add.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The single label a user types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BaseName(String);

impl BaseName {
    /// Validates a base label.
    ///
    /// Lowercased, ASCII, 1–63 bytes, letters/digits/hyphens, and no leading or
    /// trailing hyphen. A dot is rejected outright: a full domain would let a
    /// caller choose a TLD, which is exactly what the ConfigMap is for.
    pub fn parse(input: &str) -> Result<Self, DomainError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(DomainError::Empty);
        }
        if trimmed.len() > 63 {
            return Err(DomainError::TooLong(trimmed.len()));
        }
        if trimmed.contains('.') {
            return Err(DomainError::ContainsDot);
        }
        if !trimmed.is_ascii() {
            return Err(DomainError::NotAscii);
        }

        let lower = trimmed.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
            return Err(DomainError::HyphenAtEdge);
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return Err(DomainError::InvalidCharacter(
                lower
                    .chars()
                    .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
                    .unwrap_or('?'),
            ));
        }

        Ok(Self(lower))
    }

    /// The validated label.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BaseName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A base name crossed with one TLD.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DomainName {
    base: BaseName,
    tld: String,
}

impl DomainName {
    /// Combines a validated base with a TLD.
    ///
    /// The TLD is normalized but not validated against a list here; the
    /// `GtldList` is the authority, and this type is also used for domains
    /// that arrive from outside the form.
    pub fn new(base: BaseName, tld: impl AsRef<str>) -> Result<Self, DomainError> {
        let tld = normalize_tld(tld.as_ref())?;
        Ok(Self { base, tld })
    }

    /// Parses a full domain into its base and TLD.
    ///
    /// Used for the NS pre-filter and for results read back from storage, not
    /// for the lookup form.
    pub fn parse(input: &str) -> Result<Self, DomainError> {
        let trimmed = input.trim().trim_end_matches('.');
        let (base, tld) = trimmed.rsplit_once('.').ok_or(DomainError::MissingTld)?;
        let base = BaseName::parse(base)?;
        Self::new(base, tld)
    }

    /// The base label.
    pub fn base(&self) -> &BaseName {
        &self.base
    }

    /// The TLD without a leading dot.
    pub fn tld(&self) -> &str {
        &self.tld
    }

    /// The full name, `base.tld`.
    pub fn as_string(&self) -> String {
        format!("{}.{}", self.base.0, self.tld)
    }
}

impl fmt::Display for DomainName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.base.0, self.tld)
    }
}

fn normalize_tld(tld: &str) -> Result<String, DomainError> {
    let lower = tld.trim().trim_start_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return Err(DomainError::EmptyTld);
    }
    if lower.len() > 63 {
        return Err(DomainError::TldTooLong(lower.len()));
    }
    if !lower
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(DomainError::InvalidTld(lower));
    }
    Ok(lower)
}

/// Why a base name or domain could not be formed.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    /// The input was empty.
    #[error("a name is required")]
    Empty,
    /// The base label is longer than DNS allows.
    #[error("a base name may be at most 63 bytes, got {0}")]
    TooLong(usize),
    /// A full domain was supplied where one label was expected.
    #[error("enter one label, not a full domain")]
    ContainsDot,
    /// Non-ASCII input is not accepted yet.
    #[error("names must be ASCII")]
    NotAscii,
    /// A label cannot begin or end with a hyphen.
    #[error("a name cannot begin or end with a hyphen")]
    HyphenAtEdge,
    /// A character outside `[a-z0-9-]` was supplied.
    #[error("invalid character {0:?} in name")]
    InvalidCharacter(char),
    /// The input had no dot, so no TLD could be split off.
    #[error("a full domain needs at least one dot")]
    MissingTld,
    /// The TLD was empty.
    #[error("a TLD is required")]
    EmptyTld,
    /// The TLD is longer than DNS allows.
    #[error("a TLD may be at most 63 bytes, got {0}")]
    TldTooLong(usize),
    /// The TLD contains a character DNS does not allow.
    #[error("invalid TLD {0:?}")]
    InvalidTld(String),
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn accepts_and_lowercases_a_label() {
        assert_eq!(
            BaseName::parse("  Coffee ").expect("valid").as_str(),
            "coffee"
        );
        assert_eq!(
            BaseName::parse("my-brand2").expect("valid").as_str(),
            "my-brand2"
        );
    }

    #[test]
    fn rejects_full_domains_and_bad_labels() {
        assert_eq!(BaseName::parse("coffee.com"), Err(DomainError::ContainsDot));
        assert_eq!(BaseName::parse(""), Err(DomainError::Empty));
        assert_eq!(BaseName::parse("-coffee"), Err(DomainError::HyphenAtEdge));
        assert_eq!(BaseName::parse("coffee-"), Err(DomainError::HyphenAtEdge));
        assert!(matches!(
            BaseName::parse("café"),
            Err(DomainError::NotAscii)
        ));
        assert!(matches!(
            BaseName::parse("cof fee"),
            Err(DomainError::InvalidCharacter(' '))
        ));
    }

    #[test]
    fn crosses_a_base_with_a_tld() {
        let base = BaseName::parse("coffee").expect("valid");
        let domain = DomainName::new(base, ".DEV").expect("valid");
        assert_eq!(domain.as_string(), "coffee.dev");
        assert_eq!(domain.tld(), "dev");
    }

    #[test]
    fn parses_a_full_domain_for_the_pre_filter() {
        let domain = DomainName::parse("coffee.dev.").expect("valid");
        assert_eq!(domain.base().as_str(), "coffee");
        assert_eq!(domain.tld(), "dev");
    }
}
