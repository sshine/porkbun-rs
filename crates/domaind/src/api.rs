//! The daemon's internal HTTP API.
//!
//! This listener is meant for the web service on the cluster network, not for
//! the internet. It owns the queue: the web service submits a job and polls
//! it, which is what keeps one process the sole authority on the Porkbun
//! budget.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use porkbun_api::Client;
use porkbun_api::Priority;
use porkbun_core::{BaseName, GtldList, now_epoch};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::ApiError;
use crate::pipeline::{NsMetrics, NsSnapshot};
use crate::progress::Progress;
use crate::store::{Job, JobView, NewJob, NewSharedQuery, SharedQuery, Store};

/// Everything the handlers share.
#[derive(Clone)]
pub struct AppState {
    /// Persisted jobs and results.
    pub store: Arc<Store>,
    /// The approved TLDs, from the mounted ConfigMap.
    pub gtlds: Arc<GtldList>,
    /// Wakes the worker when a job is enqueued.
    pub notify: Arc<Notify>,
    /// The queue whose metrics are exposed.
    pub client: Arc<Client>,
    /// Names currently on the wire, per job.
    pub progress: Arc<Progress>,
    /// The NS pre-filter counters.
    pub ns_metrics: Arc<NsMetrics>,
    /// Unix seconds at startup.
    pub started_at: i64,
}

/// The daemon's routes.
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/v1/jobs", post(create_job).get(list_jobs))
        .route("/v1/jobs/{id}", get(get_job))
        .route("/v1/shares", post(create_share))
        .route("/v1/shares/{id}", get(get_share))
        .route("/v1/queue", get(get_queue))
        .route("/v1/gtlds", get(get_gtlds))
        .route("/metrics", get(metrics))
        .layer(middleware::from_fn(no_store));

    Router::new()
        .merge(api)
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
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

#[derive(Debug, Deserialize)]
struct CreateJob {
    base: String,
    #[serde(default)]
    priority: Option<Priority>,
    /// The suffixes this job should cross the base with. Omitted means the
    /// whole approved list, which keeps older callers working.
    #[serde(default)]
    tlds: Option<Vec<String>>,
}

async fn create_job(
    State(state): State<AppState>,
    Json(request): Json<CreateJob>,
) -> Result<(StatusCode, Json<Job>), ApiError> {
    let base =
        BaseName::parse(&request.base).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let tlds: Vec<String> = match request.tlds {
        None => state.gtlds.iter().map(str::to_owned).collect(),
        Some(requested) => approved_tlds(&state.gtlds, &requested)?,
    };
    if tlds.is_empty() {
        return Err(ApiError::internal("the gTLD list is empty"));
    }
    let job = state
        .store
        .enqueue(NewJob {
            base: base.as_str().to_owned(),
            tlds,
            priority: request.priority.unwrap_or(Priority::Interactive),
        })
        .map_err(ApiError::internal)?;
    state.notify.notify_one();
    Ok((StatusCode::CREATED, Json(job)))
}

fn approved_tlds(gtlds: &GtldList, requested: &[String]) -> Result<Vec<String>, ApiError> {
    let mut seen = std::collections::BTreeSet::new();
    for tld in requested {
        if !gtlds.contains(tld) {
            return Err(ApiError::bad_request(format!(
                "{tld} is not an approved TLD"
            )));
        }
        seen.insert(tld.trim().trim_start_matches('.').to_ascii_lowercase());
    }
    if seen.is_empty() {
        return Err(ApiError::bad_request("no TLDs were selected"));
    }
    Ok(seen.into_iter().collect())
}

#[derive(Debug, Deserialize)]
struct CreateShare {
    base: String,
    tlds: Vec<String>,
    first_pos: u16,
    renew_pos: u16,
}

async fn create_share(
    State(state): State<AppState>,
    Json(request): Json<CreateShare>,
) -> Result<(StatusCode, Json<SharedQuery>), ApiError> {
    let base =
        BaseName::parse(&request.base).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let tlds = approved_tlds(&state.gtlds, &request.tlds)?;
    let shared = state
        .store
        .save_shared_query(NewSharedQuery {
            base: base.as_str().to_owned(),
            tlds,
            first_pos: request.first_pos,
            renew_pos: request.renew_pos,
        })
        .map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(shared)))
}

async fn get_share(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SharedQuery>, ApiError> {
    match state.store.shared_query(&id).map_err(ApiError::internal)? {
        Some(shared) => Ok(Json(shared)),
        None => Err(ApiError::not_found(format!("no shared query {id}"))),
    }
}

#[derive(Debug, Deserialize)]
struct Limit {
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    25
}

async fn list_jobs(
    State(state): State<AppState>,
    Query(query): Query<Limit>,
) -> Result<Json<Vec<Job>>, ApiError> {
    let limit = query.limit.clamp(1, 200);
    state
        .store
        .recent(limit)
        .map(Json)
        .map_err(ApiError::internal)
}

async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<JobView>, ApiError> {
    match state.store.get(&id).map_err(ApiError::internal)? {
        Some(mut view) => {
            view.running = state.progress.running(&id);
            view.queued = view
                .job
                .total
                .saturating_sub(view.job.completed)
                .saturating_sub(view.running);
            Ok(Json(view))
        }
        None => Err(ApiError::not_found(format!("no job {id}"))),
    }
}

#[derive(Serialize)]
struct QueueStatus {
    #[serde(flatten)]
    queue: porkbun_api::QueueSnapshot,
    ns: NsSnapshot,
}

async fn get_queue(State(state): State<AppState>) -> Json<QueueStatus> {
    Json(QueueStatus {
        queue: state.client.metrics().await,
        ns: state.ns_metrics.snapshot(),
    })
}

#[derive(Serialize)]
struct Gtlds {
    tlds: Vec<String>,
}

async fn get_gtlds(State(state): State<AppState>) -> Json<Gtlds> {
    Json(Gtlds {
        tlds: state.gtlds.iter().map(str::to_owned).collect(),
    })
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(state): State<AppState>) -> Response {
    match state.store.ping() {
        Ok(()) => (StatusCode::OK, "ready").into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "readiness check failed");
            (StatusCode::SERVICE_UNAVAILABLE, "not ready").into_response()
        }
    }
}

async fn metrics(State(state): State<AppState>) -> Result<Response, ApiError> {
    let queue = state.client.metrics().await;
    let counts = state.store.counts().map_err(ApiError::internal)?;
    let uptime = now_epoch().saturating_sub(state.started_at).max(0);
    fn gauge(text: &mut String, name: &str, help: &str, value: u64) {
        text.push_str(&format!(
            "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n"
        ));
    }
    let mut text = String::new();
    gauge(
        &mut text,
        "domain_service_queue_queued",
        "Work accepted but not answered",
        queue.queued,
    );
    gauge(
        &mut text,
        "domain_service_queue_in_flight",
        "Porkbun requests currently on the wire",
        queue.in_flight,
    );
    gauge(
        &mut text,
        "domain_service_queue_throttled_total",
        "Porkbun 429 responses observed",
        queue.throttled,
    );
    gauge(
        &mut text,
        "domain_service_queue_completed_total",
        "Domains answered",
        queue.completed,
    );
    gauge(
        &mut text,
        "domain_service_queue_failed_total",
        "Domains that failed",
        queue.failed,
    );
    gauge(
        &mut text,
        "domain_service_queue_batches_total",
        "Batches sent",
        queue.batches,
    );
    gauge(
        &mut text,
        "domain_service_uptime_seconds",
        "Daemon uptime",
        u64::try_from(uptime).unwrap_or(0),
    );
    text.push_str("# HELP domain_service_jobs Jobs by state\n# TYPE domain_service_jobs gauge\n");
    text.push_str(&format!(
        "domain_service_jobs{{state=\"queued\"}} {}\n",
        counts.queued
    ));
    text.push_str(&format!(
        "domain_service_jobs{{state=\"running\"}} {}\n",
        counts.running
    ));
    text.push_str(&format!(
        "domain_service_jobs{{state=\"done\"}} {}\n",
        counts.done
    ));
    text.push_str(&format!(
        "domain_service_jobs{{state=\"failed\"}} {}\n",
        counts.failed
    ));
    if let Some(limit) = queue.last_limit
        && let Some(value) = limit.limit
    {
        let unit = limit.unit.map(|unit| unit.as_str()).unwrap_or("unknown");
        text.push_str(
            "# HELP domain_service_rate_limit The last limit Porkbun reported\n\
             # TYPE domain_service_rate_limit gauge\n",
        );
        text.push_str(&format!(
            "domain_service_rate_limit{{bucket=\"{}\",unit=\"{}\"}} {}\n",
            limit.bucket.as_str(),
            unit,
            value
        ));
    }
    Ok(([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use porkbun_api::{Client, LimitUnit, Rate, RateLimitConfig};
    use tower::ServiceExt;

    use super::*;

    fn state() -> AppState {
        let store = Arc::new(Store::in_memory().expect("store"));
        let gtlds = Arc::new(GtldList::new(["com".to_owned(), "dev".to_owned()]).expect("gtlds"));
        let client = Arc::new(
            Client::builder()
                .rate_limits(
                    RateLimitConfig::default().with_ns(Some(
                        Rate::new(30, std::time::Duration::from_secs(1), LimitUnit::Requests)
                            .expect("ns rate"),
                    )),
                )
                .build()
                .expect("client"),
        );
        AppState {
            store,
            gtlds,
            notify: Arc::new(Notify::new()),
            client,
            progress: Arc::new(Progress::default()),
            ns_metrics: Arc::new(NsMetrics::default()),
            started_at: now_epoch(),
        }
    }

    async fn body_json(response: Response) -> serde_json::Value {
        let bytes = to_bytes(response.into_body(), 1_048_576)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    #[tokio::test]
    async fn a_job_is_created_and_read_back() {
        let app = router(state());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/jobs")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"base":"coffee"}"#))
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = body_json(response).await;
        let id = created["id"].as_str().expect("id");
        assert_eq!(created["state"], "queued");
        assert_eq!(created["priority"], "interactive");
        assert_eq!(created["total"], 2);

        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/jobs/{id}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let view = body_json(response).await;
        assert_eq!(view["base"], "coffee");
        assert_eq!(view["results"].as_array().expect("results").len(), 0);
    }

    #[tokio::test]
    async fn a_selected_subset_of_tlds_becomes_the_job() {
        let app = router(state());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/jobs")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"base":"coffee","tlds":["dev",".DEV"]}"#))
            .expect("request");
        let response = app.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = body_json(response).await;
        assert_eq!(created["total"], 1);
        assert_eq!(created["tlds"], serde_json::json!(["dev"]));
    }

    #[tokio::test]
    async fn an_unapproved_tld_is_rejected() {
        let app = router(state());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/jobs")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"base":"coffee","tlds":["com","nope"]}"#))
            .expect("request");
        let response = app.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = body_json(response).await;
        assert!(body["error"].as_str().expect("error").contains("nope"));
    }

    #[tokio::test]
    async fn a_full_domain_is_rejected() {
        let app = router(state());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/jobs")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"base":"coffee.com"}"#))
            .expect("request");
        let response = app.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_share_is_created_and_read_back() {
        let app = router(state());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/shares")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"base":"coffee","tlds":["com",".DEV"],"first_pos":640,"renew_pos":1000}"#,
            ))
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = body_json(response).await;
        let id = created["id"].as_str().expect("id");
        assert_eq!(created["tlds"], serde_json::json!(["com", "dev"]));
        assert_eq!(created["first_pos"], 640);

        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/shares/{id}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let share = body_json(response).await;
        assert_eq!(share["base"], "coffee");
        assert_eq!(share["renew_pos"], 1000);
    }

    #[tokio::test]
    async fn an_unknown_share_is_404() {
        let app = router(state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/shares/nope")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn an_unknown_job_is_404() {
        let app = router(state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/jobs/nope")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_queue_status_carries_limits_and_ns_progress() {
        let app = router(state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/queue")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["queued"], 0);
        assert!(body["limits"].as_array().expect("limits").len() >= 2);
        assert_eq!(body["ns"]["queued"], 0);
        assert!(
            body["limits"]
                .as_array()
                .expect("limits")
                .iter()
                .any(|usage| usage["bucket"] == "ns")
        );
    }

    #[tokio::test]
    async fn readiness_checks_the_database() {
        let app = router(state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn metrics_name_the_queue_and_job_counts() {
        let app = router(state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1_048_576)
            .await
            .expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert!(text.contains("domain_service_queue_queued"));
        assert!(text.contains("domain_service_jobs{state=\"queued\"}"));
    }
}
