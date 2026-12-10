//! The public JSON API. It forwards lookups to the daemon and serves the
//! approved TLD list that the ConfigMap supplied at startup.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use porkbun_core::{BaseName, TldPool};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::daemon::DaemonClient;
use crate::error::ApiError;

/// What the handlers share.
#[derive(Clone)]
pub struct AppState {
    /// The suffixes a search may use, from the mounted ConfigMap.
    pub pool: Arc<TldPool>,
    /// The daemon holding the queue and the database.
    pub daemon: DaemonClient,
}

/// The web service's JSON routes.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/tlds", get(tlds))
        .route("/api/lookup", post(create_lookup))
        .route("/api/lookup/{id}", get(get_lookup))
        .route("/api/share", post(create_share))
        .route("/api/share/{id}", get(get_share))
        .route("/api/limits", get(get_limits))
        .route("/api/version", get(version))
        .layer(middleware::from_fn(no_store))
        .with_state(state)
}

async fn no_store(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Debug, Serialize)]
struct Tlds {
    tlds: Vec<TldEntry>,
}

async fn tlds(State(state): State<AppState>) -> Json<Tlds> {
    Json(Tlds {
        tlds: state.pool.iter().map(TldEntry::from).collect(),
    })
}

/// One suffix and its public prices, as the browser filters and sorts them.
#[derive(Debug, Serialize)]
struct TldEntry {
    tld: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    registration: Option<porkbun_core::Price>,
    #[serde(skip_serializing_if = "Option::is_none")]
    renewal: Option<porkbun_core::Price>,
}

impl TldEntry {
    fn from(entry: &porkbun_core::PoolEntry) -> Self {
        Self {
            tld: entry.tld.clone(),
            registration: entry.registration,
            renewal: entry.renewal,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Lookup {
    base: String,
    /// The suffixes to cross the base with. The client always sends them.
    #[serde(default)]
    tlds: Vec<String>,
}

async fn create_lookup(
    State(state): State<AppState>,
    Json(request): Json<Lookup>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let base =
        BaseName::parse(&request.base).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let tlds = selected_tlds(&state.pool, &request.tlds)?;
    let job = state
        .daemon
        .create_job(base.as_str(), &tlds)
        .await
        .map_err(ApiError::upstream)?;
    Ok((StatusCode::CREATED, Json(job)))
}

fn selected_tlds(pool: &TldPool, requested: &[String]) -> Result<Vec<String>, ApiError> {
    let mut tlds = Vec::new();
    for tld in requested {
        if !pool.contains(tld) {
            return Err(ApiError::bad_request(format!(
                "{tld} is not in the TLD pool"
            )));
        }
        let tld = tld.trim().trim_start_matches('.').to_ascii_lowercase();
        if !tlds.contains(&tld) {
            tlds.push(tld);
        }
    }
    if tlds.is_empty() {
        return Err(ApiError::bad_request("no TLDs were selected"));
    }
    Ok(tlds)
}

#[derive(Debug, Deserialize)]
struct CreateShare {
    base: String,
    tlds: Vec<String>,
    first_pos: u16,
    renew_pos: u16,
}

const MAX_SLIDER_POSITION: u16 = 1_000;

async fn create_share(
    State(state): State<AppState>,
    Json(request): Json<CreateShare>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let base =
        BaseName::parse(&request.base).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let tlds = selected_tlds(&state.pool, &request.tlds)?;
    if request.first_pos > MAX_SLIDER_POSITION || request.renew_pos > MAX_SLIDER_POSITION {
        return Err(ApiError::bad_request("a slider position is out of range"));
    }
    let share = state
        .daemon
        .create_share(base.as_str(), &tlds, request.first_pos, request.renew_pos)
        .await
        .map_err(ApiError::upstream)?;
    Ok((StatusCode::CREATED, Json(share)))
}

async fn get_share(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    match state
        .daemon
        .get_share(&id)
        .await
        .map_err(ApiError::upstream)?
    {
        Some(share) => Ok(Json(share)),
        None => Err(ApiError::not_found(format!("no shared query {id}"))),
    }
}

async fn get_limits(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    state
        .daemon
        .get_queue()
        .await
        .map(Json)
        .map_err(ApiError::upstream)
}

async fn get_lookup(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    match state
        .daemon
        .get_job(&id)
        .await
        .map_err(ApiError::upstream)?
    {
        Some(job) => Ok(Json(job)),
        None => Err(ApiError::not_found(format!("no lookup {id}"))),
    }
}

#[derive(Debug, Serialize)]
struct Version {
    version: &'static str,
}

async fn version() -> Json<Version> {
    Json(Version {
        version: env!("CARGO_PKG_VERSION"),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::json;
    use tower::ServiceExt;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn state(server: &MockServer) -> AppState {
        AppState {
            pool: Arc::new(
                TldPool::from_text(
                    "{\"tld\":\"com\",\"1st\":\"9.73\",\"renew\":\"10.73\"}\n\
                     {\"tld\":\"dev\",\"1st\":\"12.00\",\"renew\":\"12.00\"}\n",
                )
                .expect("pool"),
            ),
            daemon: DaemonClient::new(server.uri()).expect("daemon client"),
        }
    }

    async fn read_json(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), 1_048_576)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    #[tokio::test]
    async fn the_tld_pool_carries_prices() {
        let server = MockServer::start().await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/tlds")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let body = read_json(response).await;
        assert_eq!(
            body["tlds"],
            json!([
                {"tld": "com", "registration": "9.73", "renewal": "10.73"},
                {"tld": "dev", "registration": "12.00", "renewal": "12.00"},
            ])
        );
    }

    #[tokio::test]
    async fn a_lookup_is_forwarded_to_the_daemon() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/jobs"))
            .and(body_json(json!({
                "base": "coffee",
                "priority": "interactive",
                "tlds": ["com", "dev"],
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "job-1",
                "base": "coffee",
                "state": "queued",
                "total": 2,
                "completed": 0,
                "results": []
            })))
            .expect(1)
            .mount(&server)
            .await;

        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/lookup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"base":"coffee","tlds":["com","dev"]}"#))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = read_json(response).await;
        assert_eq!(body["id"], "job-1");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_share_is_forwarded_to_the_daemon() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/shares"))
            .and(body_json(json!({
                "base": "coffee",
                "tlds": ["com", "dev"],
                "first_pos": 640,
                "renew_pos": 1000,
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "share-1",
                "base": "coffee",
                "tlds": ["com", "dev"],
                "first_pos": 640,
                "renew_pos": 1000,
            })))
            .expect(1)
            .mount(&server)
            .await;

        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/share")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"base":"coffee","tlds":["com","dev"],"first_pos":640,"renew_pos":1000}"#,
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = read_json(response).await;
        assert_eq!(body["id"], "share-1");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_share_is_read_back_from_the_daemon() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/shares/share-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "share-1",
                "base": "coffee",
                "tlds": ["com"],
                "first_pos": 500,
                "renew_pos": 1000,
            })))
            .mount(&server)
            .await;

        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/share/share-1")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["first_pos"], 500);
    }

    #[tokio::test]
    async fn the_queue_status_is_proxied() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/queue"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "queued": 3,
                "in_flight": 1,
                "limits": [{"bucket": "bulk", "used": 30, "limit": 200}],
                "ns": {"queued": 4, "in_flight": 2},
            })))
            .mount(&server)
            .await;

        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/limits")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["queued"], 3);
        assert_eq!(body["ns"]["queued"], 4);
    }

    #[tokio::test]
    async fn an_out_of_range_slider_is_rejected() {
        let server = MockServer::start().await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/share")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"base":"coffee","tlds":["com"],"first_pos":1001,"renew_pos":0}"#,
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_tld_outside_the_pool_is_rejected_before_the_daemon() {
        let server = MockServer::start().await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/lookup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"base":"coffee","tlds":["com","nope"]}"#))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn an_empty_selection_is_rejected_before_the_daemon() {
        let server = MockServer::start().await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/lookup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"base":"coffee","tlds":[]}"#))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_full_domain_is_rejected_before_the_daemon() {
        let server = MockServer::start().await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/lookup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"base":"coffee.com","tlds":["com"]}"#))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_job_is_read_back_from_the_daemon() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/jobs/job-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "job-1",
                "base": "coffee",
                "state": "done",
                "total": 2,
                "completed": 2,
                "results": [
                    {"domain": "coffee.com", "tld": "com", "status": "available"}
                ]
            })))
            .mount(&server)
            .await;

        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/lookup/job-1")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["state"], "done");
    }

    #[tokio::test]
    async fn a_missing_job_is_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/jobs/missing"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "no job"})))
            .mount(&server)
            .await;
        let app = router(state(&server));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/lookup/missing")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
