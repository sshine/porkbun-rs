//! Tests against the real Porkbun API.
//!
//! Every test here is `#[ignore]`d, so `cargo test` — including the
//! `--all-features` run CI does — skips them and reports them as ignored. A
//! cargo feature would not work: `--all-features` would switch it on. Run them
//! deliberately:
//!
//! ```text
//! PORKBUN_API_KEY=… PORKBUN_SECRET_API_KEY=… just live-test
//! ```
//!
//! They make only read-only calls: `pricing/get` (public) and `ping`
//! (authenticated). Availability checks are deliberately absent; they spend
//! the account's bulk budget and are not something CI should do.
#![allow(clippy::expect_used)]

use std::sync::OnceLock;
use std::time::Duration;

use porkbun_api::{Client, RateLimitConfig};
use tokio::runtime::Runtime;

/// One runtime for the whole binary: the shared client keeps a pooled
/// connection whose dispatch task belongs to the runtime that dialled it.
fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Runtime::new().expect("a tokio runtime can be built"))
}

fn live<F: Future<Output = ()>>(body: F) {
    runtime().block_on(body);
}

/// Reads an environment variable, treating an empty value as absent.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn credentials() -> (String, String) {
    let api_key = env("PORKBUN_API_KEY").expect("PORKBUN_API_KEY is required");
    let secret = env("PORKBUN_SECRET_API_KEY").expect("PORKBUN_SECRET_API_KEY is required");
    (api_key, secret)
}

fn client() -> Client {
    let (api_key, secret) = credentials();
    Client::builder()
        .credentials(api_key, secret)
        .rate_limits(RateLimitConfig::default())
        .timeout(Some(Duration::from_secs(30)))
        .build()
        .expect("the live client configuration is valid")
}

#[test]
#[ignore = "talks to the real Porkbun API; run with just live-test"]
fn pricing_get_is_public() {
    live(async {
        let client = Client::builder()
            .rate_limits(RateLimitConfig::unlimited())
            .timeout(Some(Duration::from_secs(30)))
            .build()
            .expect("an anonymous client");
        let table = client.pricing_table().await.expect("pricing/get");
        let com = table.get("com").expect("com is in the public price table");
        assert!(
            com.registration.expect("a registration price").cents() > 0,
            "com has a non-zero registration price"
        );
        client.shutdown().await;
    });
}

#[test]
#[ignore = "talks to the real Porkbun API; run with just live-test"]
fn ping_authenticates() {
    live(async {
        let client = client();
        let ping = client.ping().await.expect("ping with the configured keys");
        assert_eq!(ping.status, "SUCCESS");
        client.shutdown().await;
    });
}
