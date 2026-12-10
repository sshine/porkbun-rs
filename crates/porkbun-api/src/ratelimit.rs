//! The client-side rate limiter.
//!
//! Porkbun documents two separate availability budgets per account:
//!
//! * the bulk endpoint, `POST /domain/checkDomain`, 200 **domains** per 60
//!   seconds, counted in domains rather than requests;
//! * the single endpoint, `POST /domain/checkDomain/{domain}`, 10 checks per
//!   10 seconds.
//!
//! A third policy applies to sustained scanning: an account that checks about
//! 1,800 names over three hours while registering little gets 50 names per 5
//! minutes for 24 hours. That bucket is disabled until the server reports it,
//! and [`RateLimitConfig::sustained`] can pin it.
//!
//! The limiter is a weighted sliding log per bucket, mirroring what desec-rs
//! does for deSEC's scopes. Cost is in the bucket's own unit, and the unit is
//! updated from `limits.countedIn` or `X-RateLimit-Mode` when the server
//! tells us what it really counts.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::Serialize;
use tokio::time::Instant;

use crate::error::{Error, InvalidValue, Result};

/// Longest window [`Rate::new`] accepts.
const MAX_PERIOD: Duration = Duration::from_secs(366 * 86_400);

/// The unit a bucket counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitUnit {
    /// One unit per domain checked.
    Domains,
    /// One unit per request.
    Requests,
}

impl LimitUnit {
    /// Parses the server's spelling.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "domains" | "domain" => Some(Self::Domains),
            "requests" | "request" => Some(Self::Requests),
            _ => None,
        }
    }

    /// The server's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Domains => "domains",
            Self::Requests => "requests",
        }
    }
}

/// A limit of `limit` units per `period`, counted in `unit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Units permitted per period.
    pub limit: u32,
    /// Length of the sliding window.
    pub period: Duration,
    /// What one unit means.
    pub unit: LimitUnit,
}

impl Rate {
    /// Builds a rate, rejecting a zero limit or period.
    pub fn new(limit: u32, period: Duration, unit: LimitUnit) -> Result<Self, InvalidValue> {
        if limit == 0 {
            return Err(InvalidValue::new(
                "rate",
                "limit must be greater than zero",
                limit.to_string(),
            ));
        }
        if period.is_zero() {
            return Err(InvalidValue::new(
                "rate",
                "period must be greater than zero",
                "0",
            ));
        }
        if period > MAX_PERIOD {
            return Err(InvalidValue::new(
                "rate",
                "period must be at most 366 days",
                format!("{period:?}"),
            ));
        }
        Ok(Self {
            limit,
            period,
            unit,
        })
    }

    /// A per-minute rate.
    pub fn per_minute(limit: u32, unit: LimitUnit) -> Result<Self, InvalidValue> {
        Self::new(limit, Duration::from_secs(60), unit)
    }
}

/// Which budget a call draws on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    /// `POST /domain/checkDomain`, 200 domains per 60 s.
    Bulk,
    /// `POST /domain/checkDomain/{domain}`, 10 checks per 10 s.
    Single,
    /// The sustained-scanning policy, 50 names per 5 min.
    Sustained,
    /// DNS delegation checks before a Porkbun lookup.
    Ns,
}

impl Bucket {
    /// A stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bulk => "bulk",
            Self::Single => "single",
            Self::Sustained => "sustained",
            Self::Ns => "ns",
        }
    }
}

impl std::fmt::Display for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The limits the client enforces.
#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    /// Bulk availability checks. Defaults to 200 domains / 60 s.
    pub bulk: Option<Rate>,
    /// Single availability checks. Defaults to 10 requests / 10 s.
    pub single: Option<Rate>,
    /// Sustained-scanning budget. Off until configured or reported by the
    /// server.
    pub sustained: Option<Rate>,
    /// DNS delegation checks. The daemon sets this; the Porkbun client does
    /// not draw on it.
    pub ns: Option<Rate>,
    /// Most the limiter will ever sleep for one acquisition.
    pub max_wait: Duration,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            // These are the documented defaults. The limiter still reads the
            // real values from response headers and `limits` when present.
            bulk: Rate::per_minute(200, LimitUnit::Domains).ok(),
            single: Rate::new(10, Duration::from_secs(10), LimitUnit::Requests).ok(),
            sustained: None,
            ns: None,
            max_wait: Duration::from_secs(120),
        }
    }
}

impl RateLimitConfig {
    /// No client-side limiting. `429` responses are still honoured.
    pub fn unlimited() -> Self {
        Self {
            bulk: None,
            single: None,
            sustained: None,
            ns: None,
            max_wait: Duration::ZERO,
        }
    }

    /// Replaces the bulk rate.
    pub fn with_bulk(mut self, rate: Option<Rate>) -> Self {
        self.bulk = rate;
        self
    }

    /// Replaces the single-check rate.
    pub fn with_single(mut self, rate: Option<Rate>) -> Self {
        self.single = rate;
        self
    }

    /// Replaces the sustained-scanning rate.
    pub fn with_sustained(mut self, rate: Option<Rate>) -> Self {
        self.sustained = rate;
        self
    }

    /// Replaces the DNS delegation rate.
    pub fn with_ns(mut self, rate: Option<Rate>) -> Self {
        self.ns = rate;
        self
    }

    /// Sets the longest single wait.
    pub fn with_max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = max_wait;
        self
    }

    fn rate(&self, bucket: Bucket) -> Option<Rate> {
        match bucket {
            Bucket::Bulk => self.bulk,
            Bucket::Single => self.single,
            Bucket::Sustained => self.sustained,
            Bucket::Ns => self.ns,
        }
    }
}

/// The last rate-limit information the server sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObservedLimit {
    /// The bucket it applies to.
    pub bucket: Bucket,
    /// Maximum units in the window.
    pub limit: Option<u32>,
    /// Units remaining when the response was sent.
    pub remaining: Option<u32>,
    /// The server's reset value, in whatever unit it sent (usually seconds).
    pub reset: Option<u64>,
    /// Window length, in seconds.
    pub window: Option<u64>,
    /// The unit the server says it counts.
    pub unit: Option<LimitUnit>,
    /// `X-RateLimit-Mode`, when present.
    pub mode: Option<String>,
    /// When this was observed, in Unix seconds.
    pub observed_at: i64,
}

#[derive(Debug)]
struct Hit {
    at: Instant,
    cost: u32,
}

/// How full one limiter bucket is right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BucketUsage {
    /// The budget.
    pub bucket: Bucket,
    /// Units currently inside the sliding window.
    pub used: u32,
    /// Units the window permits.
    pub limit: u32,
    /// What one unit means.
    pub unit: LimitUnit,
    /// Window length in seconds.
    pub window_seconds: u64,
    /// Seconds until the oldest hit frees its units.
    pub reset_seconds: u64,
}

#[derive(Debug)]
struct BucketState {
    rate: Rate,
    hits: VecDeque<Hit>,
    penalty_until: Option<Instant>,
}

impl BucketState {
    fn new(rate: Rate) -> Self {
        Self {
            rate,
            hits: VecDeque::new(),
            penalty_until: None,
        }
    }

    fn prune(&mut self, now: Instant) {
        while self
            .hits
            .front()
            .is_some_and(|hit| now.saturating_duration_since(hit.at) >= self.rate.period)
        {
            self.hits.pop_front();
        }
    }

    /// Drops expired hits, then says how long until `cost` more units fit.
    fn wait_for(&mut self, now: Instant, cost: u32) -> Option<Duration> {
        self.prune(now);

        let used: u32 = self.hits.iter().map(|hit| hit.cost).sum();
        let mut wait = if used.saturating_add(cost) <= self.rate.limit {
            Duration::ZERO
        } else {
            // The oldest hits expire first. Walk until enough budget has aged
            // out; the wait is until that hit's timestamp plus one window.
            let needed = used.saturating_add(cost).saturating_sub(self.rate.limit);
            let mut freed = 0_u32;
            let mut until = Duration::ZERO;
            for hit in &self.hits {
                freed = freed.saturating_add(hit.cost);
                until = hit
                    .at
                    .checked_add(self.rate.period)
                    .map(|at| at.saturating_duration_since(now))
                    .unwrap_or(Duration::MAX);
                if freed >= needed {
                    break;
                }
            }
            until
        };

        if let Some(penalty) = self.penalty_until
            && penalty > now
        {
            wait = wait.max(penalty.saturating_duration_since(now));
        }

        if wait.is_zero() { None } else { Some(wait) }
    }

    fn record(&mut self, now: Instant, cost: u32) {
        self.hits.push_back(Hit { at: now, cost });
    }
}

/// Enforces [`RateLimitConfig`] across all calls made through one client.
#[derive(Debug)]
pub struct Limiter {
    config: RwLock<RateLimitConfig>,
    state: Mutex<HashMap<Bucket, BucketState>>,
    last: RwLock<Option<ObservedLimit>>,
}

impl Limiter {
    /// Builds a limiter from a configuration.
    pub fn new(config: RateLimitConfig) -> Arc<Self> {
        let mut state = HashMap::new();
        for bucket in [Bucket::Bulk, Bucket::Single, Bucket::Sustained, Bucket::Ns] {
            if let Some(rate) = config.rate(bucket) {
                state.insert(bucket, BucketState::new(rate));
            }
        }
        Arc::new(Self {
            config: RwLock::new(config),
            state: Mutex::new(state),
            last: RwLock::new(None),
        })
    }

    /// The currently configured rate for a bucket.
    pub fn rate(&self, bucket: Bucket) -> Option<Rate> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&bucket)
            .map(|state| state.rate)
    }

    /// The largest cost a single acquisition may carry for this bucket.
    ///
    /// The queue uses this to cap a batch when the server has reported a
    /// limit lower than the documented 25-name maximum.
    pub fn max_cost(&self, bucket: Bucket) -> Option<u32> {
        self.rate(bucket).map(|rate| rate.limit)
    }

    /// The cost to charge for a batch of `domains` on `bucket`.
    pub fn cost_for(&self, bucket: Bucket, domains: usize) -> u32 {
        match self.rate(bucket) {
            Some(rate) if rate.unit == LimitUnit::Requests => 1,
            _ => u32::try_from(domains).unwrap_or(u32::MAX),
        }
    }

    /// Waits until the bucket has room for `cost`, then claims it.
    ///
    /// All-or-nothing across the buckets a call uses: a call that also draws
    /// on the sustained budget claims both or neither.
    pub async fn acquire(&self, requests: &[(Bucket, u32)]) -> Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let max_wait = self
            .config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .max_wait;

        loop {
            let (wait, blocking) = {
                let now = Instant::now();
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());

                let mut blocker: Option<(Duration, Bucket)> = None;
                for (bucket, cost) in requests {
                    let Some(entry) = state.get_mut(bucket) else {
                        continue;
                    };
                    if let Some(wait) = entry.wait_for(now, *cost)
                        && blocker.is_none_or(|(current, _)| wait > current)
                    {
                        blocker = Some((wait, *bucket));
                    }
                }

                match blocker {
                    None => {
                        for (bucket, cost) in requests {
                            if let Some(entry) = state.get_mut(bucket) {
                                entry.record(now, *cost);
                            }
                        }
                        return Ok(());
                    }
                    Some(blocker) => blocker,
                }
            };

            if wait > max_wait {
                return Err(Error::RateLimitWouldBlock {
                    bucket: blocking,
                    wait,
                    max_wait,
                });
            }
            tracing::debug!(
                bucket = %blocking,
                wait_ms = wait.as_millis(),
                "local rate limit reached, waiting"
            );
            tokio::time::sleep(wait).await;
        }
    }

    /// Records a `429` penalty so concurrent callers back off too.
    pub fn record_throttled(&self, bucket: Bucket, retry_after: Option<Duration>) {
        let Some(retry_after) = retry_after else {
            return;
        };
        let max_wait = self
            .config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .max_wait;
        let Some(until) = Instant::now().checked_add(retry_after.min(max_wait)) else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = state.get_mut(&bucket) {
            entry.penalty_until = entry.penalty_until.max(Some(until));
        }
    }

    /// Turns on the sustained-scanning budget when the server reports it.
    pub fn enable_sustained(&self, rate: Rate) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .entry(Bucket::Sustained)
            .and_modify(|entry| entry.rate = rate)
            .or_insert_with(|| BucketState::new(rate));
        let mut config = self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        config.sustained = Some(rate);
    }

    /// Updates the bucket's rate from the server's reported limit and window.
    fn set_rate(&self, bucket: Bucket, limit: u32, window: Duration, unit: Option<LimitUnit>) {
        if limit == 0 || window.is_zero() || window > MAX_PERIOD {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let unit = unit
            .or_else(|| state.get(&bucket).map(|entry| entry.rate.unit))
            .unwrap_or(LimitUnit::Requests);
        let rate = Rate {
            limit,
            period: window,
            unit,
        };
        state
            .entry(bucket)
            .and_modify(|entry| entry.rate = rate)
            .or_insert_with(|| BucketState::new(rate));
    }

    /// Reads the `X-RateLimit-*` headers and the response's `limits` object.
    pub fn observe(
        &self,
        bucket: Bucket,
        headers: &HeaderMap,
        limits: Option<&crate::types::Limits>,
        ttl_remaining: Option<i64>,
    ) {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let parse_u32 = |name: &str| header(name).and_then(|value| value.parse::<u32>().ok());
        let parse_u64 = |name: &str| header(name).and_then(|value| value.parse::<u64>().ok());

        let mode = header("x-ratelimit-mode");
        let mut unit = mode.as_deref().and_then(LimitUnit::from_wire);
        let limit = parse_u32("x-ratelimit-limit").or_else(|| limits.and_then(|l| l.limit));
        let window = parse_u64("x-ratelimit-window")
            .or_else(|| {
                limits
                    .and_then(|l| l.ttl)
                    .and_then(|ttl| u64::try_from(ttl).ok())
            })
            .or_else(|| ttl_remaining.and_then(|ttl| u64::try_from(ttl).ok()));
        let remaining = parse_u32("x-ratelimit-remaining");
        let reset = parse_u64("x-ratelimit-reset")
            .or_else(|| ttl_remaining.and_then(|ttl| u64::try_from(ttl).ok()));

        if let Some(counted) = limits.and_then(|l| l.counted_in.as_deref()) {
            unit = LimitUnit::from_wire(counted).or(unit);
        }
        if let (Some(limit), Some(window)) = (limit, window) {
            self.set_rate(bucket, limit, Duration::from_secs(window), unit);
        }

        let observed = ObservedLimit {
            bucket,
            limit,
            remaining,
            reset,
            window,
            unit,
            mode,
            observed_at: crate::now_epoch(),
        };
        *self
            .last
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(observed);
    }

    /// Every configured bucket's current fill.
    pub fn usage(&self) -> Vec<BucketUsage> {
        let now = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut usage = Vec::with_capacity(state.len());
        for bucket in [Bucket::Bulk, Bucket::Single, Bucket::Sustained, Bucket::Ns] {
            let Some(entry) = state.get_mut(&bucket) else {
                continue;
            };
            entry.prune(now);
            let used: u32 = entry.hits.iter().map(|hit| hit.cost).sum();
            let reset = entry
                .hits
                .front()
                .and_then(|hit| hit.at.checked_add(entry.rate.period))
                .map(|at| at.saturating_duration_since(now))
                .unwrap_or(Duration::ZERO);
            usage.push(BucketUsage {
                bucket,
                used,
                limit: entry.rate.limit,
                unit: entry.rate.unit,
                window_seconds: entry.rate.period.as_secs(),
                reset_seconds: reset.as_secs(),
            });
        }
        usage
    }

    /// The last observed limit, if any.
    pub fn last_limit(&self) -> Option<ObservedLimit> {
        self.last
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Parses a `Retry-After` value, which may be seconds or an HTTP date.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds.min(86_400)));
    }
    // An HTTP-date is legal but Porkbun sends whole seconds. Falling back to
    // a small fixed delay is safer than parsing a date with no dep.
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    use tokio::time::Instant;

    use super::*;
    use crate::types::Limits;

    fn rate(limit: u32, seconds: u64, unit: LimitUnit) -> Rate {
        Rate::new(limit, Duration::from_secs(seconds), unit).expect("valid rate")
    }

    fn config(bulk: Option<Rate>, sustained: Option<Rate>) -> RateLimitConfig {
        RateLimitConfig::unlimited()
            .with_bulk(bulk)
            .with_sustained(sustained)
            .with_max_wait(Duration::from_secs(600))
    }

    #[test]
    fn rates_reject_zeroes_and_overlong_windows() {
        assert!(Rate::new(0, Duration::from_secs(1), LimitUnit::Domains).is_err());
        assert!(Rate::new(1, Duration::ZERO, LimitUnit::Domains).is_err());
        assert!(Rate::new(1, Duration::from_secs(367 * 86_400), LimitUnit::Domains).is_err());
        assert!(Rate::new(1, Duration::from_secs(86_400), LimitUnit::Domains).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_admits_a_burst_then_paces() {
        let limiter = Limiter::new(config(Some(rate(2, 60, LimitUnit::Domains)), None));
        let start = Instant::now();
        limiter.acquire(&[(Bucket::Bulk, 1)]).await.expect("first");
        limiter.acquire(&[(Bucket::Bulk, 1)]).await.expect("second");
        assert_eq!(start.elapsed(), Duration::ZERO);
        limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect("third waits");
        assert_eq!(start.elapsed(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn usage_reports_every_bucket() {
        let limiter = Limiter::new(
            config(Some(rate(3, 60, LimitUnit::Domains)), None).with_ns(Some(rate(
                30,
                1,
                LimitUnit::Requests,
            ))),
        );
        limiter
            .acquire(&[(Bucket::Bulk, 2), (Bucket::Ns, 1)])
            .await
            .expect("under both");

        let usage = limiter.usage();
        let bulk = usage
            .iter()
            .find(|usage| usage.bucket == Bucket::Bulk)
            .expect("bulk");
        assert_eq!((bulk.used, bulk.limit), (2, 3));
        assert_eq!(bulk.window_seconds, 60);
        assert_eq!(bulk.reset_seconds, 60);
        let ns = usage
            .iter()
            .find(|usage| usage.bucket == Bucket::Ns)
            .expect("ns");
        assert_eq!((ns.used, ns.limit), (1, 30));
        assert_eq!(ns.unit, LimitUnit::Requests);
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_is_charged_by_the_domains_it_carries() {
        let limiter = Limiter::new(config(Some(rate(3, 60, LimitUnit::Domains)), None));
        let start = Instant::now();
        limiter.acquire(&[(Bucket::Bulk, 2)]).await.expect("two");
        limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect("one more");
        assert_eq!(start.elapsed(), Duration::ZERO);
        limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect("over the window");
        assert_eq!(start.elapsed(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn the_sustained_budget_is_checked_with_the_bulk_one() {
        let limiter = Limiter::new(config(
            Some(rate(10, 1, LimitUnit::Domains)),
            Some(rate(2, 60, LimitUnit::Domains)),
        ));
        let start = Instant::now();
        limiter
            .acquire(&[(Bucket::Bulk, 2), (Bucket::Sustained, 2)])
            .await
            .expect("under both");
        assert_eq!(start.elapsed(), Duration::ZERO);
        limiter
            .acquire(&[(Bucket::Bulk, 1), (Bucket::Sustained, 1)])
            .await
            .expect("the sustained window is full");
        assert_eq!(start.elapsed(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn a_429_penalty_is_shared_by_concurrent_callers() {
        let limiter = Limiter::new(config(Some(rate(100, 60, LimitUnit::Domains)), None));
        let start = Instant::now();
        limiter.record_throttled(Bucket::Bulk, Some(Duration::from_secs(30)));
        limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect("waits out the penalty");
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_past_the_ceiling_is_refused_without_claiming_quota() {
        let limiter = Limiter::new(
            RateLimitConfig::unlimited()
                .with_bulk(Some(rate(1, 3600, LimitUnit::Domains)))
                .with_max_wait(Duration::from_secs(5)),
        );
        limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect("first is free");
        let error = limiter
            .acquire(&[(Bucket::Bulk, 1)])
            .await
            .expect_err("an hour is over the ceiling");
        assert!(matches!(error, Error::RateLimitWouldBlock { .. }));
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_never_waits() {
        let limiter = Limiter::new(RateLimitConfig::unlimited());
        let start = Instant::now();
        for _ in 0..1_000 {
            limiter
                .acquire(&[(Bucket::Bulk, 25)])
                .await
                .expect("no limits");
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[test]
    fn a_requests_bucket_charges_one_per_call() {
        let limiter = Limiter::new(config(Some(rate(10, 10, LimitUnit::Requests)), None));
        assert_eq!(limiter.cost_for(Bucket::Bulk, 25), 1);
        assert_eq!(limiter.max_cost(Bucket::Bulk), Some(10));
    }

    #[test]
    fn counted_in_and_the_rate_headers_update_the_unit_and_window() {
        let limiter = Limiter::new(RateLimitConfig::default());
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-ratelimit-limit"),
            HeaderValue::from_static("5"),
        );
        headers.insert(
            HeaderName::from_static("x-ratelimit-window"),
            HeaderValue::from_static("10"),
        );
        headers.insert(
            HeaderName::from_static("x-ratelimit-mode"),
            HeaderValue::from_static("domains"),
        );
        headers.insert(
            HeaderName::from_static("x-ratelimit-remaining"),
            HeaderValue::from_static("3"),
        );
        limiter.observe(Bucket::Bulk, &headers, None, None);

        let rate = limiter.rate(Bucket::Bulk).expect("a rate");
        assert_eq!(rate.limit, 5);
        assert_eq!(rate.period, Duration::from_secs(10));
        assert_eq!(rate.unit, LimitUnit::Domains);
        let observed = limiter.last_limit().expect("observed");
        assert_eq!(observed.remaining, Some(3));
        assert_eq!(observed.unit, Some(LimitUnit::Domains));
    }

    #[test]
    fn the_limits_object_can_name_the_unit() {
        let limiter = Limiter::new(RateLimitConfig::default());
        let limits = Limits {
            ttl: Some(300),
            limit: Some(50),
            used: Some(2),
            counted_in: Some("domains".to_owned()),
            natural_language: None,
        };
        limiter.observe(Bucket::Bulk, &HeaderMap::new(), Some(&limits), Some(280));
        let rate = limiter.rate(Bucket::Bulk).expect("a rate");
        assert_eq!(rate.limit, 50);
        assert_eq!(rate.period, Duration::from_secs(300));
        assert_eq!(rate.unit, LimitUnit::Domains);
    }

    #[test]
    fn retry_after_is_read_in_seconds_and_capped() {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("retry-after"),
            HeaderValue::from_static("17"),
        );
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(17)));
        headers.insert(
            HeaderName::from_static("retry-after"),
            HeaderValue::from_static("999999"),
        );
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(86_400)));
        headers.insert(
            HeaderName::from_static("retry-after"),
            HeaderValue::from_static("not a number"),
        );
        assert_eq!(retry_after(&headers), None);
    }
}
