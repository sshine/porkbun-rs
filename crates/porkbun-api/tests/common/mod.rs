//! Shared harness for the mocked API tests.
//!
//! Every test runs against a wiremock server mounted at `/api/json/v3`, so the
//! paths the client builds are the real ones. Client-side limits are off and
//! retries are disabled unless a test asks otherwise, so nothing sleeps unless
//! the test is about waiting.
#![allow(clippy::expect_used, dead_code)]

use std::time::Duration;

use porkbun_api::{Client, ClientBuilder, QueueConfig, RateLimitConfig};
use serde_json::{Value, json};
use wiremock::MockServer;

/// The API key every authenticated request should carry.
pub const API_KEY: &str = "pk1_test_key";

/// The secret every authenticated request should carry.
pub const SECRET_KEY: &str = "sk1_test_secret";

/// The bulk endpoint path.
pub const BULK_PATH: &str = "/api/json/v3/domain/checkDomain";

/// A mock server and a client pointed at it.
pub async fn mock() -> (MockServer, Client) {
    let server = MockServer::start().await;
    let client = client_for(&server);
    (server, client)
}

/// A client for an existing mock server.
pub fn client_for(server: &MockServer) -> Client {
    builder_for(server)
        .build()
        .expect("mock client configuration is valid")
}

/// A client configured to retry, for the retry tests.
pub fn retrying_client_for(server: &MockServer, retries: u32) -> Client {
    builder_for(server)
        .max_retries(retries)
        .without_jitter()
        .build()
        .expect("mock client configuration is valid")
}

/// The shared builder: no limits, no timeout (so a paused clock is safe), a
/// short batching window, and test credentials.
pub fn builder_for(server: &MockServer) -> ClientBuilder {
    Client::builder()
        .base_url(format!("{}/api/json/v3", server.uri()))
        .credentials(API_KEY, SECRET_KEY)
        .rate_limits(RateLimitConfig::unlimited())
        .max_retries(0)
        .queue_config(QueueConfig {
            linger: Duration::from_millis(25),
            ..QueueConfig::default()
        })
        .without_timeout()
}

/// A client that sends no credentials, for the public endpoints.
pub fn anonymous_client_for(server: &MockServer) -> Client {
    Client::builder()
        .base_url(format!("{}/api/json/v3", server.uri()))
        .rate_limits(RateLimitConfig::unlimited())
        .max_retries(0)
        .without_timeout()
        .build()
        .expect("mock client configuration is valid")
}

/// The `X-API-Key` value the client should send.
pub fn api_key_header() -> String {
    API_KEY.to_owned()
}

/// The `X-Secret-API-Key` value the client should send.
pub fn secret_key_header() -> String {
    SECRET_KEY.to_owned()
}

/// One answered domain, as Porkbun renders it.
pub fn answer(avail: &str, price: Option<&str>, renewal: Option<&str>) -> Value {
    let mut value = json!({ "avail": avail });
    if let Some(price) = price {
        value["price"] = json!(price);
    }
    if let Some(renewal) = renewal {
        value["additional"] = json!({ "renewal": { "price": renewal } });
    }
    value
}

/// A successful bulk response for the supplied `(name, answer)` pairs.
pub fn bulk_response(entries: &[(&str, Value)]) -> Value {
    let domains = entries
        .iter()
        .map(|(name, answer)| ((*name).to_owned(), answer.clone()))
        .collect::<serde_json::Map<_, _>>();
    json!({
        "status": "SUCCESS",
        "checked": entries.len(),
        "domains": domains,
        "invalid": [],
        "unresolved": [],
        "limits": {
            "limit": 200,
            "TTL": 60,
            "used": entries.len(),
            "countedIn": "domains",
            "naturalLanguage": "test"
        }
    })
}

/// A wiremock responder that echoes the request's domains back as available
/// names, so a test can inspect how the client split a large list.
#[derive(Clone, Copy, Default)]
pub struct BulkEcho;

impl wiremock::Respond for BulkEcho {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).expect("the client sends JSON");
        let domains = body["domains"]
            .as_array()
            .expect("the client sends a domains array");
        let entries: Vec<(&str, Value)> = domains
            .iter()
            .map(|domain| {
                (
                    domain.as_str().expect("a domain string"),
                    answer("yes", Some("9.73"), Some("10.73")),
                )
            })
            .collect();
        wiremock::ResponseTemplate::new(200).set_body_json(bulk_response(&entries))
    }
}
