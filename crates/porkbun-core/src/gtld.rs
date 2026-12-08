//! The pre-approved suffix list.
//!
//! One file, `config/gtlds.txt`, is embedded at compile time and copied into
//! the Helm chart as a ConfigMap. It is Porkbun's full catalog, one suffix per
//! line, including multi-label suffixes such as `co.uk`; a line beginning with
//! `#` and a blank line are ignored. Delete lines you do not want.
//!
//! The parser sorts and de-duplicates, so the embedded list, the ConfigMap and
//! the chart's copy compare equal as sets even if someone reorders them.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;

use crate::domain::{BaseName, DomainError, DomainName};

/// The list of TLDs and public suffixes a lookup may cross a base name with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GtldList {
    tlds: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GtldFile {
    tlds: Vec<String>,
}

impl GtldList {
    /// The list committed at `config/gtlds.txt`.
    pub fn embedded() -> Result<Self, GtldError> {
        Self::from_text(include_str!("../../../config/gtlds.txt"))
    }

    /// Parses the committed text shape: one suffix per line, `#` comments.
    pub fn from_text(input: &str) -> Result<Self, GtldError> {
        let entries = input.lines().filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                None
            } else {
                Some(line.to_owned())
            }
        });
        Self::new(entries)
    }

    /// Parses the older TOML shape, kept for a caller that still has one.
    pub fn from_toml(input: &str) -> Result<Self, GtldError> {
        let file: GtldFile = toml::from_str(input).map_err(GtldError::Parse)?;
        Self::new(file.tlds)
    }

    /// Reads and parses a ConfigMap mount.
    ///
    /// A `.toml` path is parsed as TOML; every other path is the line-oriented
    /// text shape.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, GtldError> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path).map_err(|source| GtldError::Io {
            path: path.display().to_string(),
            source,
        })?;
        if path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"))
        {
            Self::from_toml(&input)
        } else {
            Self::from_text(&input)
        }
    }

    /// Validates, normalizes, sorts and de-duplicates a list.
    ///
    /// Each entry is a TLD or a multi-label public suffix. Every label is
    /// checked separately, so `co.uk` and `com.au` are valid and `co..uk` is
    /// not.
    pub fn new(tlds: impl IntoIterator<Item = String>) -> Result<Self, GtldError> {
        let mut unique = BTreeSet::new();
        for raw in tlds {
            let tld = raw.trim().trim_matches('.').to_ascii_lowercase();
            if tld.is_empty() {
                return Err(GtldError::Empty);
            }
            if tld.len() > 253 {
                return Err(GtldError::TooLong(tld));
            }
            for label in tld.split('.') {
                if label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                {
                    return Err(GtldError::Invalid(tld));
                }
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

    /// Whether a suffix is on the list, accepting a leading dot and any case.
    pub fn contains(&self, tld: &str) -> bool {
        let tld = tld.trim().trim_matches('.').to_ascii_lowercase();
        self.tlds.binary_search(&tld).is_ok()
    }

    /// The longest known suffix of a domain, or `None` when it has none.
    ///
    /// `coffee.co.uk` returns `co.uk`; `coffee.com` returns `com`. A suffix
    /// the list does not know is not guessed at here.
    pub fn suffix_of<'a>(&self, domain: &'a str) -> Option<&'a str> {
        let domain = domain.trim_end_matches('.');
        for (index, _) in domain.match_indices('.') {
            let suffix = &domain[index + 1..];
            if self.contains(suffix) {
                return Some(suffix);
            }
        }
        None
    }

    /// The number of suffixes.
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
    /// A suffix was longer than DNS allows.
    #[error("suffix {0:?} is longer than 253 bytes or has a label longer than 63")]
    TooLong(String),
    /// A suffix contained a label DNS does not allow.
    #[error("suffix {0:?} contains an invalid label")]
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
        assert!(
            list.len() >= 800,
            "the committed list is Porkbun's full catalog"
        );
        assert!(list.contains("com"));
        assert!(list.contains(".DEV"));
        assert!(list.contains("co.uk"));
        assert!(list.contains("com.au"));
        assert!(!list.contains("not-a-tld"));
        assert_eq!(list.iter().collect::<Vec<_>>(), {
            let mut sorted: Vec<_> = list.iter().collect();
            sorted.sort_unstable();
            sorted
        });
    }

    #[test]
    fn parses_the_committed_text_shape() {
        let list = GtldList::from_text("# a comment\n\ncom\n.co.uk\n  DEV  \n# another\n")
            .expect("valid")
            .iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(list, ["co.uk", "com", "dev"]);
    }

    #[test]
    fn normalizes_deduplicates_and_sorts() {
        let list = GtldList::new([
            "DEV".to_owned(),
            ".com".to_owned(),
            "com".to_owned(),
            "CO.UK".to_owned(),
            "co.uk".to_owned(),
            "io".to_owned(),
        ])
        .expect("valid")
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        assert_eq!(list, ["co.uk", "com", "dev", "io"]);
    }

    #[test]
    fn rejects_bad_entries() {
        assert!(matches!(
            GtldList::new([String::new()]),
            Err(GtldError::Empty)
        ));
        for bad in ["bad tld", "co..uk", "-co.uk", "co.uk-"] {
            assert!(
                matches!(GtldList::new([bad.to_owned()]), Err(GtldError::Invalid(_))),
                "{bad} should be rejected"
            );
        }
        assert!(matches!(
            GtldList::new(Vec::new()),
            Err(GtldError::EmptyList)
        ));
    }

    #[test]
    fn finds_the_longest_known_suffix() {
        let list =
            GtldList::new(["com".to_owned(), "uk".to_owned(), "co.uk".to_owned()]).expect("valid");
        assert_eq!(list.suffix_of("coffee.co.uk"), Some("co.uk"));
        assert_eq!(list.suffix_of("a.b.co.uk."), Some("co.uk"));
        assert_eq!(list.suffix_of("coffee.com"), Some("com"));
        assert_eq!(list.suffix_of("coffee.unknown"), None);
    }

    #[test]
    fn crosses_every_tld() {
        let base = BaseName::parse("coffee").expect("valid");
        let list =
            GtldList::new(["com".to_owned(), "dev".to_owned(), "co.uk".to_owned()]).expect("valid");
        let domains = list.domains(&base).expect("valid");
        assert_eq!(
            domains.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["coffee.co.uk", "coffee.com", "coffee.dev"]
        );
    }
}
