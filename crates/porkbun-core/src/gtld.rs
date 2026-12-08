//! The pre-approved gTLD list.
//!
//! One file, `config/gtlds.toml`, is embedded at compile time and copied into
//! the Helm chart as a ConfigMap. The parser sorts and de-duplicates, so the
//! embedded list, the ConfigMap and the chart's copy compare equal as sets
//! even if someone reorders them.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;

use crate::domain::{BaseName, DomainError, DomainName};

/// The list of TLDs a lookup may cross a base name with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GtldList {
    tlds: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GtldFile {
    tlds: Vec<String>,
}

impl GtldList {
    /// The list committed at `config/gtlds.toml`.
    pub fn embedded() -> Result<Self, GtldError> {
        Self::from_toml(include_str!("../../../config/gtlds.toml"))
    }

    /// Parses the TOML shape the ConfigMap carries.
    pub fn from_toml(input: &str) -> Result<Self, GtldError> {
        let file: GtldFile = toml::from_str(input).map_err(GtldError::Parse)?;
        Self::new(file.tlds)
    }

    /// Reads and parses a ConfigMap mount.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, GtldError> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path).map_err(|source| GtldError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_toml(&input)
    }

    /// Validates, normalizes, sorts and de-duplicates a list.
    pub fn new(tlds: impl IntoIterator<Item = String>) -> Result<Self, GtldError> {
        let mut unique = BTreeSet::new();
        for raw in tlds {
            let tld = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if tld.is_empty() {
                return Err(GtldError::Empty);
            }
            if tld.len() > 63 {
                return Err(GtldError::TooLong(tld));
            }
            if !tld
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(GtldError::Invalid(tld));
            }
            unique.insert(tld);
        }
        if unique.is_empty() {
            return Err(GtldError::EmptyList);
        }
        Ok(Self {
            tlds: unique.into_iter().collect(),
        })
    }

    /// Iterates the TLDs in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.tlds.iter().map(String::as_str)
    }

    /// Whether a TLD is on the list, accepting a leading dot and any case.
    pub fn contains(&self, tld: &str) -> bool {
        let tld = tld.trim().trim_start_matches('.').to_ascii_lowercase();
        self.tlds.binary_search(&tld).is_ok()
    }

    /// The number of TLDs.
    pub fn len(&self) -> usize {
        self.tlds.len()
    }

    /// True when the list has no TLDs, which the constructor rejects.
    pub fn is_empty(&self) -> bool {
        self.tlds.is_empty()
    }

    /// Crosses a base name with every TLD.
    pub fn domains(&self, base: &BaseName) -> Result<Vec<DomainName>, DomainError> {
        self.tlds
            .iter()
            .map(|tld| DomainName::new(base.clone(), tld))
            .collect()
    }
}

/// Why a gTLD list could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum GtldError {
    /// The file could not be read.
    #[error("could not read {path}")]
    Io {
        /// The path that failed.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The TOML did not match the expected shape.
    #[error("could not parse the gTLD list")]
    Parse(#[source] toml::de::Error),
    /// A TLD was empty.
    #[error("the gTLD list contains an empty entry")]
    Empty,
    /// A TLD was longer than DNS allows.
    #[error("TLD {0:?} is longer than 63 bytes")]
    TooLong(String),
    /// A TLD contained a character DNS does not allow.
    #[error("TLD {0:?} contains an invalid character")]
    Invalid(String),
    /// The list had no entries.
    #[error("the gTLD list is empty")]
    EmptyList,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn the_embedded_list_is_valid() {
        let list = GtldList::embedded().expect("the committed list parses");
        assert!(list.len() >= 40, "a lookup should have a useful choice");
        assert!(list.contains("com"));
        assert!(list.contains(".DEV"));
        assert!(!list.contains("not-a-tld"));
        assert_eq!(list.iter().collect::<Vec<_>>(), {
            let mut sorted: Vec<_> = list.iter().collect();
            sorted.sort_unstable();
            sorted
        });
    }

    #[test]
    fn normalizes_deduplicates_and_sorts() {
        let list = GtldList::new([
            "DEV".to_owned(),
            ".com".to_owned(),
            "com".to_owned(),
            "io".to_owned(),
        ])
        .expect("valid")
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        assert_eq!(list, ["com", "dev", "io"]);
    }

    #[test]
    fn rejects_bad_entries() {
        assert!(matches!(
            GtldList::new([String::new()]),
            Err(GtldError::Empty)
        ));
        assert!(matches!(
            GtldList::new(["bad tld".to_owned()]),
            Err(GtldError::Invalid(_))
        ));
        assert!(matches!(
            GtldList::new(Vec::new()),
            Err(GtldError::EmptyList)
        ));
    }

    #[test]
    fn crosses_every_tld() {
        let base = BaseName::parse("coffee").expect("valid");
        let list = GtldList::new(["com".to_owned(), "dev".to_owned()]).expect("valid");
        let domains = list.domains(&base).expect("valid");
        assert_eq!(
            domains.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["coffee.com", "coffee.dev"]
        );
    }
}
