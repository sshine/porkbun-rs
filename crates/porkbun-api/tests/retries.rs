//! 429 handling, `Retry-After`, server errors and exhaustion.
#![allow(clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use porkbun_api::{Error, Priority};
use serde_json::json;
use tokio::time::Instant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const PING_PATH: &str = "/api/json/v3/ping";

fn ok_ping() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"status": "SUCCESS"}))
}

#[tokio::test(start_paused = true)]
async fn a_429_with_retry_after_is_waited_out_and_retried() {
    let (server, _) = mock().await;
    let client = retrying_client_for(&server, 2);

    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "1")
                .set_body_json(json!({
                    "status": "ERROR",
                    "code": "RATE_LIMIT_EXCEEDED",
                    "message": "slow down"
                })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(ok_ping())
        .with_priority(2)
        .mount(&server)
        .await;

    let start = Instant::now();
    client.ping().await.expect("the retry succeeds");
    assert!(
        start.elapsed() >= Duration::from_secs(1),
        "honoured Retry-After"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_error_is_retried_with_backoff() {
    let (server, _) = mock().await;
    let client = retrying_client_for(&server, 2);

    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(ok_ping())
        .with_priority(2)
        .mount(&server)
        .await;

    let start = Instant::now();
    client.ping().await.expect("the retry succeeds");
    assert!(
        start.elapsed() >= Duration::from_millis(500),
        "waited the first backoff step"
    );
}

#[tokio::test(start_paused = true)]
async fn a_persistent_429_becomes_a_rate_limited_error() {
    let (server, _) = mock().await;
    let client = retrying_client_for(&server, 1);

    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "1")
                .set_body_json(json!({
                    "status": "ERROR",
                    "code": "RATE_LIMIT_EXCEEDED",
                    "message": "slow down"
                })),
        )
        .mount(&server)
        .await;

    let error = client.ping().await.expect_err("the retry budget runs out");
    assert!(matches!(error, Error::RateLimited { .. }), "{error:?}");
    assert!(error.is_rate_limited());
}

#[tokio::test]
async fn a_persistent_server_error_becomes_an_api_error() {
    let (server, _) = mock().await;
    let client = retrying_client_for(&server, 1);

    Mock::given(method("POST"))
        .and(path(PING_PATH))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let error = client.ping().await.expect_err("the retry budget runs out");
    assert_eq!(error.status().map(|status| status.as_u16()), Some(500));
}

#[tokio::test]
async fn a_200_error_envelope_naming_rate_limits_is_retried() {
    let (server, _) = mock().await;
    let client = retrying_client_for(&server, 1);

    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ERROR",
            "code": "RATE_LIMIT_EXCEEDED",
            "reason": "SUSTAINED_BULK_CHECKING",
            "message": "scanning detected"
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(bulk_response(&[(
            "coffee.com",
            answer("yes", Some("9.73"), None),
        )])))
        .with_priority(2)
        .mount(&server)
        .await;

    let row = client
        .check_domain("coffee.com", Priority::Batch)
        .await
        .expect("the retry succeeds");
    assert_eq!(row.domain, "coffee.com");
}
