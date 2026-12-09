//! The selectable TLD pool.
//!
//! `config/tlds.jsonl` is the dataset the browser offers: one compact object
//! per line, `{"tld":"com","1st":"$11.81","renew":"$11.81"}`, sorted by TLD.
//! Only a suffix in this file may be searched, which is what keeps the UI from
//! offering a suffix Porkbun cannot sell.
//!
//! The prices here are the ones the browser filters and sorts by before any
//! lookup happens. A lookup still asks Porkbun, whose answer is authoritative.

use std::path::Path;

use serde::Deserialize;

use crate::{GtldList, Price};

/// One pool entry: a suffix and its public prices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolEntry {
    /// The suffix, lowercase and without a leading dot.
    pub tld: String,
    /// First-year registration price.
    pub registration: Option<Price>,
    /// Renewal price.
    pub renewal: Option<Price>,
}

/// Why a pool file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    /// The file could not be read.
    #[error("could not read {path}")]
    Io {
        /// The path that failed.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A line was not a JSON object with a `tld`.
    #[error("line {line} is not a pool entry")]
    Parse {
        /// The 1-based line number.
        line: usize,
    },
    /// A suffix was not a valid domain suffix.
    #[error("line {line} has an invalid suffix: {tld}")]
    Invalid {
        /// The 1-based line number.
        line: usize,
        /// The suffix as written.
        tld: String,
    },
    /// A price was not a decimal amount.
    #[error("line {line} has an unreadable price: {price}")]
    Price {
        /// The 1-based line number.
        line: usize,
        /// The price as written.
        price: String,
    },
    /// The pool had no entries.
    #[error("the TLD pool is empty")]
    Empty,
}

#[derive(Debug, Deserialize)]
struct Row {
    tld: String,
    #[serde(rename = "1st")]
    first: Option<String>,
    renew: Option<String>,
}

/// The suffix pool and its prices, sorted by suffix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TldPool {
    entries: Vec<PoolEntry>,
}

impl TldPool {
    /// The list committed at `config/tlds.jsonl`.
    pub fn embedded() -> Result<Self, PoolError> {
        Self::from_text(include_str!("../../../config/tlds.jsonl"))
    }

    /// Reads a JSONL pool from disk.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, PoolError> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path).map_err(|source| PoolError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_text(&input)
    }

    /// Parses the compact JSONL shape, ignoring blank and `#` lines.
    pub fn from_text(input: &str) -> Result<Self, PoolError> {
        let mut entries = Vec::new();
        for (index, line) in input.lines().enumerate() {
            let line_no = index + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let row: Row =
                serde_json::from_str(line).map_err(|_| PoolError::Parse { line: line_no })?;
            let tld = row.tld.trim().trim_matches('.').to_ascii_lowercase();
            if GtldList::new([tld.clone()]).is_err() {
                return Err(PoolError::Invalid { line: line_no, tld });
            }
            let parse = |value: Option<String>| match value {
                None => Ok(None),
                Some(text) => Price::parse(&text).map(Some).map_err(|_| PoolError::Price {
                    line: line_no,
                    price: text,
                }),
            };
            entries.push(PoolEntry {
                tld,
                registration: parse(row.first)?,
                renewal: parse(row.renew)?,
            });
        }
        if entries.is_empty() {
            return Err(PoolError::Empty);
        }
        entries.sort_by(|a, b| a.tld.cmp(&b.tld));
        entries.dedup_by(|a, b| a.tld == b.tld);
        Ok(Self { entries })
    }

    /// The entries, sorted by suffix.
    pub fn iter(&self) -> impl Iterator<Item = &PoolEntry> {
        self.entries.iter()
    }

    /// The suffixes, sorted.
    pub fn tlds(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.tld.as_str())
    }

    /// Whether a suffix may be searched, accepting a leading dot and any case.
    pub fn contains(&self, tld: &str) -> bool {
        let tld = tld.trim().trim_start_matches('.').to_ascii_lowercase();
        self.entries
            .binary_search_by(|entry| entry.tld.as_str().cmp(&tld))
            .is_ok()
    }

    /// The number of suffixes.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the pool has no suffixes, which the constructor rejects.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn the_embedded_pool_parses_and_covers_the_defaults() {
        let pool = TldPool::embedded().expect("the committed pool parses");
        assert!(pool.len() > 400, "the pool is the searchable suffix list");
        for tld in ["com", "net", "org"] {
            assert!(pool.contains(tld), "{tld} is a default selection");
        }
        assert!(pool.contains(".DEV"));
        assert!(!pool.contains("not-a-tld"));
        let tlds: Vec<_> = pool.tlds().collect();
        let mut sorted = tlds.clone();
        sorted.sort_unstable();
        assert_eq!(tlds, sorted);
    }

    #[test]
    fn parses_the_compact_shape_and_prices() {
        let pool = TldPool::from_text(
            "# a comment\n\
             {\"tld\":\"com\",\"1st\":\"$11.81\",\"renew\":\"$11.81\"}\n\
             \n\
             {\"tld\":\"fan\",\"1st\":\"$6.69\",\"renew\":\"$48.92\",\"discount\":\"$48.92\"}\n",
        )
        .expect("valid");
        let entries: Vec<_> = pool.iter().cloned().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].tld, "com");
        assert_eq!(entries[0].registration, Price::parse("11.81").ok());
        assert_eq!(entries[0].renewal, Price::parse("11.81").ok());
        assert_eq!(entries[1].tld, "fan");
        assert_eq!(entries[1].renewal, Price::parse("48.92").ok());
    }

    #[test]
    fn rejects_lines_it_cannot_read() {
        assert!(matches!(TldPool::from_text(""), Err(PoolError::Empty)));
        assert!(matches!(
            TldPool::from_text("not json\n"),
            Err(PoolError::Parse { line: 1 })
        ));
        assert!(matches!(
            TldPool::from_text("{\"tld\":\"bad tld\"}\n"),
            Err(PoolError::Invalid { line: 1, .. })
        ));
        assert!(matches!(
            TldPool::from_text("{\"tld\":\"com\",\"1st\":\"cheap\"}\n"),
            Err(PoolError::Price { line: 1, .. })
        ));
    }
}
