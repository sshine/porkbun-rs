//! The HTTP client, authentication, retries and the public `Client` facade.
//!
//! Every availability check goes through the [`QueueHandle`]; `ping`, `ip`
//! and the public pricing table do not draw the availability budget, so they
//! are called directly. Credentials travel only in headers and are held in a
//! [`Secret`] that redacts itself in `Debug` and `Display`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use porkbun_core::{DomainResult, PriceTable, now_epoch};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;
use url::Url;

use crate::error::{Error, Result, truncate};
use crate::queue::{BulkChecker, Priority, QueueConfig, QueueHandle, QueueMetrics, QueueSnapshot};
use crate::ratelimit::{
    Bucket, LimitUnit, Limiter, ObservedLimit, Rate, RateLimitConfig, retry_after,
};
use crate::types::{BulkRequest, BulkResponse, IpResponse, Limits, PingResponse, PricingResponse};

/// The public Porkbun API.
pub const DEFAULT_BASE_URL: &str = "https://api.porkbun.com/api/json/v3/";

/// `User-Agent` sent unless the builder overrides it.
pub const DEFAULT_USER_AGENT: &str = concat!("porkbun-rs/", env!("CARGO_PKG_VERSION"));

/// A credential that must not appear in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps a secret value.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// The underlying value. Reach for this at the point of use, so every
    /// place a secret escapes is greppable.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl<T: Into<String>> From<T> for Secret {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone)]
struct Auth {
    api_key: Secret,
    secret_api_key: Secret,
}

impl Auth {
    fn headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("x-api-key", self.api_key.expose()),
            ("x-secret-api-key", self.secret_api_key.expose()),
        ] {
            let value = HeaderValue::from_str(value).map_err(|_| {
                Error::Invalid(
                    "a credential contains characters that cannot go in an HTTP header".to_owned(),
                )
            })?;
            headers.insert(HeaderName::from_static(name), value);
        }
        Ok(headers)
    }
}

/// Retry behaviour for throttled and transiently failed requests.
#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// Retries after the first attempt. Zero disables retrying.
    pub max_retries: u32,
    /// First backoff step for server errors; doubles per attempt.
    pub initial_backoff: Duration,
    /// Longest single sleep, whether from `Retry-After` or backoff.
    pub max_delay: Duration,
    /// Whether to add up to half a step of jitter.
    pub jitter: bool,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(500),
            max_delay: Duration::from_secs(60),
            jitter: true,
        }
    }
}

impl RetryConfig {
    fn backoff(&self, attempt: u32) -> Duration {
        let base = self
            .initial_backoff
            .saturating_mul(1_u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX))
            .min(self.max_delay);
        if !self.jitter || base.is_zero() {
            return base;
        }
        let half = base.as_millis().max(1) / 2;
        let extra = rand::random_range(0..=half);
        base.saturating_add(Duration::from_millis(u64::try_from(extra).unwrap_or(0)))
    }
}

/// The queue's HTTP side, shared by the actor and the facade.
#[derive(Clone)]
struct HttpCore {
    http: reqwest::Client,
    base: Url,
    auth: Option<Auth>,
    retry: RetryConfig,
    limiter: Arc<Limiter>,
    metrics: Arc<QueueMetrics>,
}

#[async_trait]
impl BulkChecker for HttpCore {
    async fn check_bulk(&self, domains: &[String]) -> Result<Vec<DomainResult>> {
        HttpCore::check_bulk(self, domains).await
    }

    fn max_batch_size(&self) -> usize {
        self.limiter
            .max_cost(Bucket::Bulk)
            .map(|limit| usize::try_from(limit).unwrap_or(25))
            .unwrap_or(25)
            .clamp(1, 25)
    }

    fn last_limit(&self) -> Option<ObservedLimit> {
        self.limiter.last_limit()
    }
}

impl HttpCore {
    fn auth_headers(&self) -> Result<HeaderMap> {
        match &self.auth {
            Some(auth) => auth.headers(),
            None => Err(Error::Invalid(
                "this endpoint needs PORKBUN_API_KEY and PORKBUN_SECRET_API_KEY".to_owned(),
            )),
        }
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.base
            .join(path)
            .map_err(|error| Error::Url(error.to_string()))
    }

    /// The buckets a check draws on: its own budget, plus the sustained
    /// policy when the server has turned it on.
    fn check_buckets(&self, bucket: Bucket, domains: usize) -> Vec<(Bucket, u32)> {
        let cost = self.limiter.cost_for(bucket, domains);
        let mut buckets = vec![(bucket, cost)];
        if self.limiter.rate(Bucket::Sustained).is_some() {
            buckets.push((Bucket::Sustained, cost));
        }
        buckets
    }

    async fn check_bulk(&self, domains: &[String]) -> Result<Vec<DomainResult>> {
        if domains.is_empty() {
            return Ok(Vec::new());
        }
        if domains.len() > 25 {
            return Err(Error::Invalid(format!(
                "a bulk availability call carries at most 25 names, got {}",
                domains.len()
            )));
        }
        let body = serde_json::to_value(BulkRequest { domains })
            .map_err(|error| Error::Encode(error.to_string()))?;
        let response: BulkResponse = self
            .request_json(
                Method::POST,
                "domain/checkDomain",
                Some(body),
                true,
                self.check_buckets(Bucket::Bulk, domains.len()),
                Some(Bucket::Bulk),
                "BulkResponse",
                true,
            )
            .await?;
        Ok(response.into_results(domains, now_epoch()))
    }

    #[allow(dead_code)]
    async fn check_single(&self, domain: &str) -> Result<DomainResult> {
        let path = format!("domain/checkDomain/{domain}");
        let response: crate::types::SingleCheckResponse = self
            .request_json(
                Method::POST,
                &path,
                Some(serde_json::json!({})),
                true,
                self.check_buckets(Bucket::Single, 1),
                Some(Bucket::Single),
                "SingleCheckResponse",
                true,
            )
            .await?;
        let answer = response.response.ok_or_else(|| Error::Api {
            status: StatusCode::OK,
            method: Method::POST,
            path: path.clone(),
            code: response.code,
            detail: response
                .message
                .unwrap_or_else(|| "the check returned no response object".to_owned()),
        })?;
        let tld = crate::types::tld_of(domain);
        Ok(answer.to_result(domain, &tld, now_epoch()))
    }

    async fn pricing(&self, tlds: Option<&[String]>) -> Result<PriceTable> {
        let path = match tlds {
            Some(tlds) if !tlds.is_empty() => {
                format!("pricing/get?tlds={}", tlds.join(","))
            }
            _ => "pricing/get".to_owned(),
        };
        let response: PricingResponse = self
            .request_json(
                Method::GET,
                &path,
                None,
                false,
                Vec::new(),
                None,
                "PricingResponse",
                true,
            )
            .await?;
        Ok(response.into_table())
    }

    async fn ping(&self) -> Result<PingResponse> {
        self.request_json(
            Method::POST,
            "ping",
            Some(serde_json::json!({})),
            true,
            Vec::new(),
            None,
            "PingResponse",
            true,
        )
        .await
    }

    async fn ip(&self) -> Result<String> {
        let response: IpResponse = self
            .request_json(
                Method::GET,
                "ip",
                None,
                false,
                Vec::new(),
                None,
                "IpResponse",
                true,
            )
            .await?;
        response
            .your_ip
            .ok_or_else(|| Error::Invalid("the IP response named no address".to_owned()))
    }

    /// Sends one JSON request, honouring the local limiter and server
    /// throttling, and retrying only calls that are safe to replay.
    #[allow(clippy::too_many_arguments)]
    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        auth: bool,
        buckets: Vec<(Bucket, u32)>,
        observe_bucket: Option<Bucket>,
        expected: &'static str,
        replayable: bool,
    ) -> Result<T> {
        let attempts = if replayable {
            self.retry.max_retries.saturating_add(1)
        } else {
            1
        };
        let url = self.url(path)?;

        for attempt in 0..attempts {
            if !buckets.is_empty() {
                self.limiter.acquire(&buckets).await?;
            }

            let mut request = self.http.request(method.clone(), url.clone());
            if auth {
                request = request.headers(self.auth_headers()?);
            }
            request = request.header(ACCEPT, "application/json");
            if let Some(body) = &body {
                request = request.header(CONTENT_TYPE, "application/json").json(body);
            }

            let response = request.send().await.map_err(Error::transport)?;
            let status = response.status();
            let headers = response.headers().clone();
            let text = response.text().await.map_err(Error::transport)?;
            // A 5xx or 429 may carry a plain-text body (a proxy in front of
            // the API often does), so parsing is not the first thing that
            // happens: the status still decides whether this is retryable.
            let (parsed, parse_error) = match serde_json::from_str::<Value>(&text) {
                Ok(value) => (Some(value), None),
                Err(error) => (None, Some(error)),
            };
            let status_field = parsed
                .as_ref()
                .and_then(|value| value.get("status"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let code = parsed
                .as_ref()
                .and_then(|value| value.get("code"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let reason = parsed
                .as_ref()
                .and_then(|value| value.get("reason"))
                .and_then(Value::as_str);
            let message = parsed
                .as_ref()
                .and_then(|value| value.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| truncate(&text, 512));

            if let Some(bucket) = observe_bucket {
                let limits = parsed.as_ref().and_then(|value| {
                    value
                        .get("limits")
                        .and_then(|limits| serde_json::from_value::<Limits>(limits.clone()).ok())
                });
                let ttl_remaining = parsed
                    .as_ref()
                    .and_then(|value| value.get("ttlRemaining"))
                    .and_then(Value::as_i64);
                self.limiter
                    .observe(bucket, &headers, limits.as_ref(), ttl_remaining);
            }

            let rate_limited = status == StatusCode::TOO_MANY_REQUESTS
                || code.as_deref() == Some("RATE_LIMIT_EXCEEDED");
            if rate_limited {
                self.metrics.record_throttled();
                if reason == Some("SUSTAINED_BULK_CHECKING")
                    && let Ok(rate) = Rate::new(50, Duration::from_secs(300), LimitUnit::Domains)
                {
                    self.limiter.enable_sustained(rate);
                }
                let retry_after = retry_after(&headers);
                let bucket = observe_bucket.unwrap_or(Bucket::Bulk);
                self.limiter.record_throttled(bucket, retry_after);
                if attempt + 1 < attempts {
                    let delay = retry_after
                        .map(|delay| delay.min(self.retry.max_delay))
                        .unwrap_or_else(|| self.retry.backoff(attempt));
                    tracing::warn!(
                        %method,
                        path,
                        attempt,
                        delay_ms = delay.as_millis(),
                        "Porkbun throttled the request; backing off"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                return Err(Error::RateLimited {
                    attempts: attempt + 1,
                    retry_after,
                    detail: message,
                });
            }

            if status.is_server_error() {
                if attempt + 1 < attempts {
                    let delay = self.retry.backoff(attempt);
                    tracing::warn!(
                        %method,
                        path,
                        status = status.as_u16(),
                        attempt,
                        delay_ms = delay.as_millis(),
                        "Porkbun returned a server error; retrying"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                return Err(Error::Api {
                    status,
                    method: method.clone(),
                    path: path.to_owned(),
                    code,
                    detail: message,
                });
            }

            if !status.is_success() {
                return Err(Error::Api {
                    status,
                    method: method.clone(),
                    path: path.to_owned(),
                    code,
                    detail: message,
                });
            }

            let Some(value) = parsed else {
                // A 2xx that is not JSON is a decode failure, not an API
                // error: the status promised a body the client understands.
                let message = parse_error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "invalid JSON".to_owned());
                return Err(Error::decode(expected, &text, message));
            };

            if status_field.as_deref() != Some("SUCCESS") {
                return Err(Error::Api {
                    status,
                    method: method.clone(),
                    path: path.to_owned(),
                    code,
                    detail: message,
                });
            }

            return serde_json::from_value(value)
                .map_err(|error| Error::decode(expected, &text, error));
        }

        // `attempts` is at least 1 and every loop iteration either returns or
        // continues only while attempts remain, so this is unreachable.
        Err(Error::RateLimited {
            attempts,
            retry_after: None,
            detail: "retry budget exhausted".to_owned(),
        })
    }
}

struct CachedPricing {
    table: PriceTable,
    fetched_at: Instant,
}

struct PricingCache {
    state: AsyncMutex<Option<CachedPricing>>,
    ttl: Duration,
}

/// An asynchronous Porkbun API client.
///
/// Cheap to clone: clones share one connection pool, one limiter, one queue
/// and one price cache. Every availability check goes through that queue, so
/// concurrent callers pace against the same Porkbun budget.
#[derive(Clone)]
pub struct Client {
    core: Arc<HttpCore>,
    queue: QueueHandle,
    pricing: Arc<PricingCache>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.core.base)
            .field("authenticated", &self.core.auth.is_some())
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Starts building a client.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// A client with credentials and every default in place.
    pub fn new(api_key: impl Into<Secret>, secret_api_key: impl Into<Secret>) -> Result<Self> {
        Self::builder().credentials(api_key, secret_api_key).build()
    }

    /// The base URL requests are built against.
    pub fn base_url(&self) -> &Url {
        &self.core.base
    }

    /// Checks a batch of names through the queue. Duplicates are removed
    /// before they reach the network and restored in the returned order.
    pub async fn check_domains<I, S>(
        &self,
        domains: I,
        priority: Priority,
    ) -> Result<Vec<DomainResult>>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let requested: Vec<String> = domains.into_iter().map(Into::into).collect();
        if requested.is_empty() {
            return Ok(Vec::new());
        }

        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for domain in &requested {
            if seen.insert(domain.clone()) {
                unique.push(domain.clone());
            }
        }

        let mut receivers = Vec::with_capacity(unique.len());
        for domain in &unique {
            receivers.push(self.queue.enqueue(domain.clone(), priority).await?);
        }

        let mut answers = HashMap::new();
        for (domain, receiver) in unique.into_iter().zip(receivers) {
            let result = receiver.await.map_err(|_| Error::QueueClosed)??;
            answers.insert(domain, result);
        }

        Ok(requested
            .into_iter()
            .map(|domain| {
                answers.get(&domain).cloned().unwrap_or_else(|| {
                    DomainResult::unknown(
                        domain.clone(),
                        crate::types::tld_of(&domain).to_owned(),
                        now_epoch(),
                        "the queue returned no answer for this name",
                    )
                })
            })
            .collect())
    }

    /// Checks one name through the queue.
    pub async fn check_domain(
        &self,
        domain: impl Into<String>,
        priority: Priority,
    ) -> Result<DomainResult> {
        self.check_domains([domain.into()], priority)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Invalid("no domain was supplied".to_owned()))
    }

    /// The public price table, cached for [`ClientBuilder::pricing_ttl`].
    ///
    /// Returns a stale table rather than an error when a refresh fails, so a
    /// transient outage does not blank the price column.
    pub async fn pricing_table(&self) -> Result<PriceTable> {
        let mut state = self.pricing.state.lock().await;
        if let Some(cached) = state.as_ref()
            && cached.fetched_at.elapsed() < self.pricing.ttl
        {
            return Ok(cached.table.clone());
        }
        match self.core.pricing(None).await {
            Ok(table) => {
                *state = Some(CachedPricing {
                    table: table.clone(),
                    fetched_at: Instant::now(),
                });
                Ok(table)
            }
            Err(error) => match state.as_ref() {
                Some(cached) => {
                    tracing::warn!(
                        error = %error,
                        "pricing refresh failed; serving the cached table"
                    );
                    Ok(cached.table.clone())
                }
                None => Err(error),
            },
        }
    }

    /// Authenticated `ping`, which also proves the credentials.
    pub async fn ping(&self) -> Result<PingResponse> {
        self.core.ping().await
    }

    /// The public IP Porkbun sees. No credentials required.
    pub async fn ip(&self) -> Result<String> {
        self.core.ip().await
    }

    /// A point-in-time queue snapshot, including every rate bucket's fill.
    pub async fn metrics(&self) -> QueueSnapshot {
        let mut snapshot = self.queue.snapshot().await;
        snapshot.limits = self.core.limiter.usage();
        snapshot
    }

    /// The limiter shared by Porkbun checks and the daemon's NS pre-filter.
    pub fn limiter(&self) -> Arc<Limiter> {
        Arc::clone(&self.core.limiter)
    }

    /// Drains the queue and stops its actor. Further checks fail with
    /// [`Error::QueueClosed`].
    pub async fn shutdown(&self) {
        self.queue.shutdown().await;
    }
}

/// Builds a [`Client`].
#[derive(Clone)]
pub struct ClientBuilder {
    base_url: String,
    api_key: Option<Secret>,
    secret_api_key: Option<Secret>,
    user_agent: String,
    timeout: Option<Duration>,
    rate_limits: RateLimitConfig,
    retry: RetryConfig,
    queue: QueueConfig,
    pricing_ttl: Duration,
    http: Option<reqwest::Client>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            api_key: None,
            secret_api_key: None,
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            timeout: Some(Duration::from_secs(30)),
            rate_limits: RateLimitConfig::default(),
            retry: RetryConfig::default(),
            queue: QueueConfig::default(),
            pricing_ttl: Duration::from_secs(6 * 60 * 60),
            http: None,
        }
    }
}

impl ClientBuilder {
    /// Overrides the API base URL. A trailing slash is added if missing.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Sets the API key. Both credentials are required for authenticated
    /// calls.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Sets the secret API key.
    pub fn secret_api_key(mut self, key: impl Into<Secret>) -> Self {
        self.secret_api_key = Some(key.into());
        self
    }

    /// Sets both credentials.
    pub fn credentials(
        mut self,
        api_key: impl Into<Secret>,
        secret_api_key: impl Into<Secret>,
    ) -> Self {
        self.api_key = Some(api_key.into());
        self.secret_api_key = Some(secret_api_key.into());
        self
    }

    /// Overrides the `User-Agent`.
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Sets the per-attempt request timeout. `None` disables it, which a test
    /// with a paused clock needs.
    pub fn timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Disables the per-attempt request timeout.
    pub fn without_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Replaces the client-side rate limits.
    pub fn rate_limits(mut self, rate_limits: RateLimitConfig) -> Self {
        self.rate_limits = rate_limits;
        self
    }

    /// Sets the longest single local rate-limit wait.
    pub fn max_rate_limit_wait(mut self, max_wait: Duration) -> Self {
        self.rate_limits = self.rate_limits.with_max_wait(max_wait);
        self
    }

    /// Replaces the retry configuration.
    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    /// Sets the retry count, keeping the other retry defaults.
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.retry.max_retries = max_retries;
        self
    }

    /// Sets the first backoff step.
    pub fn initial_backoff(mut self, backoff: Duration) -> Self {
        self.retry.initial_backoff = backoff;
        self
    }

    /// Turns jitter off, for deterministic tests.
    pub fn without_jitter(mut self) -> Self {
        self.retry.jitter = false;
        self
    }

    /// Replaces the queue configuration.
    pub fn queue_config(mut self, queue: QueueConfig) -> Self {
        self.queue = queue;
        self
    }

    /// Sets how long a fetched price table is considered fresh.
    pub fn pricing_ttl(mut self, ttl: Duration) -> Self {
        self.pricing_ttl = ttl;
        self
    }

    /// Supplies a pre-built HTTP client, for a proxy or a custom TLS setup.
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = Some(http);
        self
    }

    /// Builds the client and spawns its queue actor.
    pub fn build(self) -> Result<Client> {
        if self.api_key.is_some() != self.secret_api_key.is_some() {
            return Err(Error::Invalid(
                "supply both PORKBUN_API_KEY and PORKBUN_SECRET_API_KEY, or neither".to_owned(),
            ));
        }
        let auth = match (self.api_key, self.secret_api_key) {
            (Some(api_key), Some(secret_api_key)) => Some(Auth {
                api_key,
                secret_api_key,
            }),
            _ => None,
        };

        let normalized = if self.base_url.ends_with('/') {
            self.base_url
        } else {
            format!("{}/", self.base_url)
        };
        let base = Url::parse(&normalized).map_err(|error| Error::Url(error.to_string()))?;
        if base.cannot_be_a_base() {
            return Err(Error::Url(format!("{normalized} cannot be a base URL")));
        }

        let http = match self.http {
            Some(http) => http,
            None => {
                let mut builder = reqwest::Client::builder().user_agent(&self.user_agent);
                if let Some(timeout) = self.timeout {
                    builder = builder.timeout(timeout);
                }
                builder.build().map_err(Error::transport)?
            }
        };

        let limiter = Limiter::new(self.rate_limits);
        let metrics = Arc::new(QueueMetrics::default());
        let core = Arc::new(HttpCore {
            http,
            base,
            auth,
            retry: self.retry,
            limiter,
            metrics: Arc::clone(&metrics),
        });
        let checker: Arc<dyn BulkChecker> = Arc::new(HttpCore::clone(&core));
        let queue = QueueHandle::spawn(checker, self.queue, Arc::clone(&metrics));
        let pricing = Arc::new(PricingCache {
            state: AsyncMutex::new(None),
            ttl: self.pricing_ttl,
        });

        Ok(Client {
            core,
            queue,
            pricing,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn secrets_do_not_render_themselves() {
        let secret = Secret::new("do-not-log-me");
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(secret.to_string(), "<redacted>");
        assert_eq!(secret.expose(), "do-not-log-me");
    }

    #[test]
    fn retry_backoff_doubles_and_is_capped() {
        let retry = RetryConfig {
            max_retries: 4,
            initial_backoff: Duration::from_millis(500),
            max_delay: Duration::from_secs(2),
            jitter: false,
        };
        assert_eq!(retry.backoff(0), Duration::from_millis(500));
        assert_eq!(retry.backoff(1), Duration::from_secs(1));
        assert_eq!(retry.backoff(2), Duration::from_secs(2));
        assert_eq!(retry.backoff(3), Duration::from_secs(2));
    }

    #[test]
    fn a_single_credential_is_rejected_at_build_time() {
        let error = Client::builder()
            .api_key("only-one")
            .build()
            .expect_err("a half credential is a configuration error");
        assert!(matches!(error, Error::Invalid(_)));
    }

    #[tokio::test]
    async fn the_base_url_gains_a_trailing_slash() {
        let server = "https://example.test/api/json/v3";
        let client = Client::builder()
            .base_url(server)
            .rate_limits(RateLimitConfig::unlimited())
            .build()
            .expect("valid");
        assert_eq!(
            client.base_url().as_str(),
            "https://example.test/api/json/v3/"
        );
        client.shutdown().await;
    }
}
