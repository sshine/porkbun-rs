//! A load-shaped test: ten names, a five-domain budget, a mocked server and a
//! paused clock. It proves the queue never puts more than the configured
//! number of domains on the wire in one window, even when it has to wait.
#![allow(clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use porkbun_api::{LimitUnit, Priority, QueueConfig, Rate, RateLimitConfig};
use serde_json::json;
use tokio::time::Instant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Echoes the request's domains and reports the same five-domain budget the
/// client was configured with. The common `BulkEcho` reports Porkbun's real
/// 200-domain limit, which would (correctly) raise the budget after the first
/// response and make this test vacuous.
#[derive(Clone, Copy)]
struct LimitedEcho {
    limit: u32,
}

impl Respond for LimitedEcho {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value =
            serde_json::from_slice(&request.body).expect("the client sends JSON");
        let domains = body["domains"]
            .as_array()
            .expect("the client sends a domains array");
        let answered = domains
            .iter()
            .map(|domain| {
                (
                    domain.as_str().expect("a domain string").to_owned(),
                    json!({"avail": "yes", "price": "9.73"}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        ResponseTemplate::new(200).set_body_json(json!({
            "status": "SUCCESS",
            "domains": answered,
            "limits": {
                "limit": self.limit,
                "TTL": 60,
                "countedIn": "domains"
            }
        }))
    }
}

#[tokio::test(start_paused = true)]
async fn the_limiter_never_exceeds_its_budget_under_a_backlog() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(BULK_PATH))
        .respond_with(LimitedEcho { limit: 5 })
        .mount(&server)
        .await;

    // Five domains per minute is deliberately tiny: ten names take two
    // windows, and the second batch cannot be sent until the first ages out.
    let client = builder_for(&server)
        .rate_limits(
            RateLimitConfig::unlimited()
                .with_bulk(Some(
                    Rate::new(5, Duration::from_secs(60), LimitUnit::Domains).expect("valid rate"),
                ))
                .with_max_wait(Duration::from_secs(600)),
        )
        .queue_config(QueueConfig {
            linger: Duration::from_millis(100),
            ..QueueConfig::default()
        })
        .max_retries(0)
        .without_timeout()
        .build()
        .expect("valid client");

    let names: Vec<String> = (0..10).map(|i| format!("name{i}.com")).collect();
    let start = Instant::now();
    let rows = client
        .check_domains(names, Priority::Batch)
        .await
        .expect("all ten are answered");
    assert_eq!(rows.len(), 10);

    // Two batches of five, not one of ten: the limiter capped the batch size.
    let requests = server.received_requests().await.expect("requests");
    let sizes: Vec<usize> = requests
        .iter()
        .map(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
            body["domains"].as_array().expect("domains").len()
        })
        .collect();
    assert_eq!(sizes, [5, 5]);
    assert!(
        start.elapsed() >= Duration::from_secs(60),
        "the second window had to wait: {:?}",
        start.elapsed()
    );

    let snapshot = client.metrics().await;
    assert_eq!(snapshot.completed, 10);
    assert_eq!(snapshot.batches, 2);
    client.shutdown().await;
}
