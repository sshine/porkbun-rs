//! An async client for the Porkbun API v3, with a bounded priority queue and
//! a rate limiter keyed on what Porkbun actually counts.
//!
//! ```no_run
//! # async fn run() -> Result<(), porkbun_api::Error> {
//! use porkbun_api::{Client, Priority};
//!
//! let client = Client::new("pk1_...", "sk1_...")?;
//! let rows = client
//!     .check_domains(["coffee.com", "coffee.dev"], Priority::Interactive)
//!     .await?;
//! for row in rows {
//!     println!("{}: {:?}", row.domain, row.status);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The queue lives here rather than in the daemon: the daemon, the web
//! service and tests all reach Porkbun through the same limiter and the same
//! batching window.

pub mod client;
pub mod error;
pub mod queue;
pub mod ratelimit;
pub mod types;

pub use client::{
    Client, ClientBuilder, DEFAULT_BASE_URL, DEFAULT_USER_AGENT, RetryConfig, Secret,
};
pub use error::{Error, InvalidValue, Result};
pub use queue::{Priority, QueueConfig, QueueSnapshot};
pub use ratelimit::{
    Bucket, BucketUsage, LimitUnit, Limiter, ObservedLimit, Rate, RateLimitConfig,
};
pub use types::PingResponse;

/// Seconds since the Unix epoch.
pub fn now_epoch() -> i64 {
    porkbun_core::now_epoch()
}
