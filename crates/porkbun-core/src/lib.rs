//! Shared types for the Porkbun toolkit.
//!
//! This crate has no HTTP dependency. It owns the things every other crate
//! needs to agree on: the gTLD list, domain and price types, the result model
//! and its sorting, and — behind the `dns` feature — the NS pre-filter.
//!
//! The frontend depends on it with `default-features = false`, so the same
//! sort implementation runs in the browser and in tests without dragging
//! Tokio or a DNS resolver into WebAssembly.

pub mod check;
pub mod domain;
pub mod gtld;
pub mod pool;
pub mod price;
pub mod sort;

#[cfg(feature = "dns")]
pub mod ns;

pub use check::{DomainResult, DomainStatus, PriceSource};
pub use domain::{BaseName, DomainError, DomainName};
pub use gtld::{GtldError, GtldList};
pub use pool::{PoolEntry, PoolError, TldPool};
pub use price::{Price, PriceError, PriceTable, TldPrice};
pub use sort::{SortMode, sort_results};

/// Seconds since the Unix epoch.
pub fn now_epoch() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}
