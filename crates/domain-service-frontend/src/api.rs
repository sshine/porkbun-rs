//! The browser's calls to the web service.

use gloo_net::http::Request;
use serde_json::json;

use crate::model::{JobView, LimitsView, SharedQuery, Tlds};

async fn decode<T: serde::de::DeserializeOwned>(
    response: gloo_net::http::Response,
) -> Result<T, String> {
    if !(200..300).contains(&response.status()) {
        let status = response.status();
        let text = response.text().await.unwrap_or_else(|_| String::new());
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                if text.is_empty() {
                    format!("the server answered HTTP {status}")
                } else {
                    text
                }
            });
        return Err(message);
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("could not read the server's answer: {error}"))
}

/// The selectable suffix pool and its prices.
pub async fn tlds() -> Result<Vec<crate::model::TldPrice>, String> {
    let response = Request::get("/api/tlds")
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<Tlds>(response).await.map(|tlds| tlds.tlds)
}

/// Submits an interactive lookup for a base and a chosen set of suffixes.
pub async fn create_lookup(base: &str, tlds: &[String]) -> Result<JobView, String> {
    let response = Request::post("/api/lookup")
        .header("Content-Type", "application/json")
        .json(&json!({ "base": base, "tlds": tlds }))
        .map_err(|error| format!("could not encode the request: {error}"))?
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<JobView>(response).await
}

/// Reads a job's current state.
pub async fn get_lookup(id: &str) -> Result<JobView, String> {
    let response = Request::get(&format!("/api/lookup/{id}"))
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<JobView>(response).await
}

/// Saves a search behind a share id.
pub async fn create_share(
    base: &str,
    tlds: &[String],
    first_pos: u16,
    renew_pos: u16,
) -> Result<SharedQuery, String> {
    let response = Request::post("/api/share")
        .header("Content-Type", "application/json")
        .json(&json!({
            "base": base,
            "tlds": tlds,
            "first_pos": first_pos,
            "renew_pos": renew_pos,
        }))
        .map_err(|error| format!("could not encode the request: {error}"))?
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<SharedQuery>(response).await
}

/// Reads the search behind a share id.
pub async fn get_share(id: &str) -> Result<SharedQuery, String> {
    let response = Request::get(&format!("/api/share/{id}"))
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<SharedQuery>(response).await
}

/// The daemon's live queue and rate-limit counters.
pub async fn limits() -> Result<LimitsView, String> {
    let response = Request::get("/api/limits")
        .send()
        .await
        .map_err(|error| format!("could not reach the server: {error}"))?;
    decode::<LimitsView>(response).await
}
