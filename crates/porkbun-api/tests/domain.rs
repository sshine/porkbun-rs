//! Availability checks: request shape, headers, invalid/unresolved outcomes,
//! batching and decode failures.
#![allow(clippy::expect_used)]

mod common;

use common::*;
use porkbun_api::{Error, Priority};
use porkbun_core::{DomainStatus, PriceSource};
use serde_json::json;
use wiremock::matchers::{any, body_json, header, method, path};
use wiremock::{Mock, ResponseTemplate};

#[tokio::test]
async fn a_bulk_check_sends_both_credentials_and_returns_typed_rows() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .and(header("x-api-key", api_key_header().as_str()))
        .and(header("x-secret-api-key", secret_key_header().as_str()))
        .and(body_json(json!({
            "domains": ["coffee.com", "coffee.dev"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(bulk_response(&[
            ("coffee.com", answer("yes", Some("9.73"), Some("10.73"))),
            ("coffee.dev", answer("no", Some("12.00"), Some("12.00"))),
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let rows = client
        .check_domains(
            ["coffee.com".to_owned(), "coffee.dev".to_owned()],
            Priority::Interactive,
        )
        .await
        .expect("a successful check");

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].status, DomainStatus::Available);
    assert_eq!(rows[0].registration.expect("registration").cents(), 973);
    assert_eq!(rows[0].renewal.expect("renewal").cents(), 1073);
    assert_eq!(rows[0].price_source, PriceSource::PorkbunCheck);
    assert_eq!(rows[1].status, DomainStatus::Taken);
    server.verify().await;
}

#[tokio::test]
async fn a_single_name_still_uses_the_bulk_endpoint() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .and(body_json(json!({"domains": ["coffee.com"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(bulk_response(&[(
            "coffee.com",
            answer("yes", Some("9.73"), None),
        )])))
        .expect(1)
        .mount(&server)
        .await;

    let row = client
        .check_domain("coffee.com", Priority::Interactive)
        .await
        .expect("a check");
    assert_eq!(row.status, DomainStatus::Available);
    server.verify().await;
}

#[tokio::test]
async fn invalid_unresolved_and_missing_are_three_outcomes() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "SUCCESS",
            "domains": {"coffee.com": answer("yes", None, None)},
            "invalid": [{"domain": "coffee.bad", "reason": "Unsupported TLD"}],
            "unresolved": ["coffee.io"],
            "limits": {"limit": 200, "TTL": 60, "countedIn": "domains"}
        })))
        .mount(&server)
        .await;

    let rows = client
        .check_domains(
            [
                "coffee.com".to_owned(),
                "coffee.bad".to_owned(),
                "coffee.io".to_owned(),
                "coffee.net".to_owned(),
            ],
            Priority::Batch,
        )
        .await
        .expect("a successful check");

    assert_eq!(rows[0].status, DomainStatus::Available);
    assert_eq!(rows[1].status, DomainStatus::Invalid);
    assert_eq!(rows[1].reason.as_deref(), Some("Unsupported TLD"));
    assert_eq!(rows[2].status, DomainStatus::Unknown);
    assert!(
        rows[2]
            .reason
            .as_deref()
            .expect("reason")
            .contains("registry")
    );
    assert_eq!(rows[3].status, DomainStatus::Unknown);
    assert!(
        rows[3]
            .reason
            .as_deref()
            .expect("reason")
            .contains("did not mention")
    );
}

#[tokio::test]
async fn duplicates_are_removed_before_the_request_and_restored_after() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .and(body_json(json!({"domains": ["coffee.com"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(bulk_response(&[(
            "coffee.com",
            answer("yes", Some("9.73"), None),
        )])))
        .expect(1)
        .mount(&server)
        .await;

    let rows = client
        .check_domains(
            ["coffee.com".to_owned(), "coffee.com".to_owned()],
            Priority::Batch,
        )
        .await
        .expect("a check");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], rows[1]);
    server.verify().await;
}

#[tokio::test]
async fn a_large_list_is_split_into_batches_of_at_most_twenty_five() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .and(any())
        .respond_with(BulkEcho)
        .mount(&server)
        .await;

    let names: Vec<String> = (0..30).map(|i| format!("name{i}.com")).collect();
    let rows = client
        .check_domains(names, Priority::Batch)
        .await
        .expect("a check");
    assert_eq!(rows.len(), 30);

    let requests = server.received_requests().await.expect("requests");
    let mut sizes: Vec<usize> = requests
        .iter()
        .map(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
            body["domains"].as_array().expect("domains").len()
        })
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [5, 25]);
}

#[tokio::test]
async fn a_malformed_body_is_a_decode_error_not_a_panic() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_raw("not json", "application/json"))
        .mount(&server)
        .await;

    let error = client
        .check_domain("coffee.com", Priority::Batch)
        .await
        .expect_err("a decode failure");
    assert!(matches!(error, Error::Decode { .. }), "{error:?}");
}

#[tokio::test]
async fn an_error_envelope_with_http_200_is_an_api_error() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ERROR",
            "code": "INVALID_DOMAIN",
            "message": "The domain is not valid"
        })))
        .mount(&server)
        .await;

    let error = client
        .check_domain("coffee.com", Priority::Batch)
        .await
        .expect_err("an error envelope");
    match error {
        Error::Api { status, code, .. } => {
            assert_eq!(status.as_u16(), 200);
            assert_eq!(code.as_deref(), Some("INVALID_DOMAIN"));
        }
        other => panic!("expected an API error, got {other:?}"),
    }
}

#[tokio::test]
async fn an_http_error_status_is_an_api_error() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "status": "ERROR",
            "code": "BULK_CHECK_TOO_MANY",
            "message": "More than 25 domains"
        })))
        .mount(&server)
        .await;

    let error = client
        .check_domain("coffee.com", Priority::Batch)
        .await
        .expect_err("an error status");
    assert_eq!(error.status().map(|status| status.as_u16()), Some(400));
}

#[tokio::test]
async fn the_public_pricing_table_needs_no_credentials_and_is_cached() {
    let server = wiremock::MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/json/v3/pricing/get"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "SUCCESS",
            "pricing": {
                "com": {"registration": "9.73", "renewal": "10.73"},
                "dev": {"registration": "12.00", "renewal": "12.00"}
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = anonymous_client_for(&server);
    let first = client.pricing_table().await.expect("pricing");
    let second = client.pricing_table().await.expect("cached pricing");
    assert_eq!(
        first
            .get("com")
            .expect("com")
            .registration
            .expect("price")
            .cents(),
        973
    );
    assert_eq!(first, second);
    server.verify().await;
}

#[tokio::test]
async fn ping_authenticates_and_ip_does_not() {
    let (server, client) = mock().await;
    Mock::given(method("POST"))
        .and(path("/api/json/v3/ping"))
        .and(header("x-api-key", api_key_header().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "SUCCESS",
            "yourIp": "203.0.113.7"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/json/v3/ip"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "SUCCESS",
            "yourIp": "203.0.113.7"
        })))
        .mount(&server)
        .await;

    let ping = client.ping().await.expect("ping");
    assert_eq!(ping.ip(), Some("203.0.113.7"));
    assert_eq!(client.ip().await.expect("ip"), "203.0.113.7");
}
