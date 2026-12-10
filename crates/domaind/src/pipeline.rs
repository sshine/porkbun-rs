//! The lookup pipeline: cross the base name with the approved TLDs, remove
//! delegated names, then let Porkbun decide.
//!
//! The NS stage is deliberately allowed to remove a name and nothing else.
//! `Unknown` (SERVFAIL, timeout) passes through to Porkbun; only a name with
//! NS records is skipped, and it is stored as taken with
//! [`PriceSource::NsDelegation`] so the row says why no price was fetched.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use porkbun_api::{Bucket, Client, Error as ApiError, Limiter, Priority};
use porkbun_core::ns::{Delegation, DelegationChecker, HickoryResolver, NsConfig};
use porkbun_core::{
    BaseName, DomainError, DomainName, DomainResult, DomainStatus, PriceSource, PriceTable,
    now_epoch,
};
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// A point-in-time view of the NS pre-filter.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NsSnapshot {
    /// Names accepted but not answered yet.
    pub queued: u64,
    /// Names currently on the wire.
    pub in_flight: u64,
    /// Names answered.
    pub completed: u64,
    /// Name tasks that panicked.
    pub failed: u64,
}

/// Counters for the NS pre-filter.
#[derive(Debug, Default)]
pub struct NsMetrics {
    queued: AtomicU64,
    in_flight: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
}

impl NsMetrics {
    /// The current counters.
    pub fn snapshot(&self) -> NsSnapshot {
        NsSnapshot {
            queued: self.queued.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
        }
    }

    fn accepted(&self) {
        self.queued.fetch_add(1, Ordering::Relaxed);
    }

    fn started(&self) {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    fn finished(&self) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
        self.queued.fetch_sub(1, Ordering::Relaxed);
        self.completed.fetch_add(1, Ordering::Relaxed);
    }

    fn panicked(&self) {
        // A panic is rare and metrics are advisory, so a plain saturating
        // update is enough; it must not wrap if the task died before starting.
        let in_flight = self.in_flight.load(Ordering::Relaxed);
        self.in_flight
            .store(in_flight.saturating_sub(1), Ordering::Relaxed);
        let queued = self.queued.load(Ordering::Relaxed);
        self.queued
            .store(queued.saturating_sub(1), Ordering::Relaxed);
        self.failed.fetch_add(1, Ordering::Relaxed);
    }
}

/// Names per Porkbun batch.
///
/// The API accepts at most 25 names per availability call, and the frontend
/// counts them as in flight one batch at a time.
const CHECK_BATCH: usize = 25;

/// The Porkbun side of the pipeline.
#[async_trait]
pub trait DomainChecker: Send + Sync {
    /// Checks names through the client's queue.
    async fn check(
        &self,
        domains: Vec<String>,
        priority: Priority,
    ) -> Result<Vec<DomainResult>, ApiError>;
}

#[async_trait]
impl DomainChecker for Client {
    async fn check(
        &self,
        domains: Vec<String>,
        priority: Priority,
    ) -> Result<Vec<DomainResult>, ApiError> {
        self.check_domains(domains, priority).await
    }
}

/// The NS pre-filter.
#[async_trait]
pub trait NsPrefilter: Send + Sync {
    /// Classifies one name as delegated, not delegated, or unknown.
    async fn check(&self, domain: &str) -> Delegation;
}

/// The production pre-filter, backed by hickory.
pub struct HickoryPrefilter {
    checker: DelegationChecker<HickoryResolver>,
    limiter: Arc<Limiter>,
}

impl HickoryPrefilter {
    /// Builds a resolver from the configured nameservers.
    pub fn new(config: &NsConfig, limiter: Arc<Limiter>) -> Result<Self, ApiError> {
        let resolver = HickoryResolver::new(config).map_err(|error| {
            ApiError::Invalid(format!("could not build the DNS resolver: {error}"))
        })?;
        Ok(Self {
            checker: DelegationChecker::new(resolver, config.clone()),
            limiter,
        })
    }
}

#[async_trait]
impl NsPrefilter for HickoryPrefilter {
    async fn check(&self, domain: &str) -> Delegation {
        if let Err(error) = self.limiter.acquire(&[(Bucket::Ns, 1)]).await {
            tracing::warn!(domain, error = %error, "the NS rate limit refused a lookup");
            return Delegation::Unknown {
                reason: format!("the NS rate limit could not admit the lookup: {error}"),
            };
        }
        self.checker.check(domain).await
    }
}

/// The public price table, used only to fill a price the check omitted.
#[async_trait]
pub trait PriceProvider: Send + Sync {
    /// The cached public pricing table.
    async fn table(&self) -> Result<PriceTable, ApiError>;
}

#[async_trait]
impl PriceProvider for Client {
    async fn table(&self) -> Result<PriceTable, ApiError> {
        self.pricing_table().await
    }
}

/// The pipeline's dependencies.
pub struct Pipeline {
    checker: Arc<dyn DomainChecker>,
    ns: Arc<dyn NsPrefilter>,
    prices: Arc<dyn PriceProvider>,
    ns_concurrency: usize,
    ns_metrics: Arc<NsMetrics>,
}

impl Pipeline {
    /// Wraps the three stages.
    pub fn new(
        checker: Arc<dyn DomainChecker>,
        ns: Arc<dyn NsPrefilter>,
        prices: Arc<dyn PriceProvider>,
        ns_concurrency: usize,
    ) -> Self {
        Self {
            checker,
            ns,
            prices,
            ns_concurrency: ns_concurrency.max(1),
            ns_metrics: Arc::new(NsMetrics::default()),
        }
    }

    /// The NS pre-filter counters, for the status endpoint.
    pub fn ns_metrics(&self) -> Arc<NsMetrics> {
        Arc::clone(&self.ns_metrics)
    }

    /// Runs one job, calling `on_result` as each row is ready.
    ///
    /// A result is delivered only once, and the callback is the persistence
    /// point: a restart replays a job idempotently and the store's
    /// `INSERT ... ON CONFLICT` overwrites any row that was already saved.
    /// ## Progress
    ///
    /// `on_running` is called with the names handed to Porkbun in one batch,
    /// before the request leaves. The UI uses it to tell "still queued" from
    /// "in flight"; it is an in-memory hint, never persisted.
    pub async fn run<F, G>(
        &self,
        base: &str,
        tlds: &[String],
        priority: Priority,
        mut on_running: G,
        mut on_result: F,
    ) -> Result<(), PipelineError>
    where
        F: FnMut(&DomainResult) + Send,
        G: FnMut(&[String]) + Send,
    {
        let base = BaseName::parse(base)?;
        if tlds.is_empty() {
            return Err(PipelineError::NoTlds);
        }
        let domains: Vec<DomainName> = tlds
            .iter()
            .map(|tld| DomainName::new(base.clone(), tld))
            .collect::<Result<_, _>>()?;
        let names: Vec<String> = domains.iter().map(ToString::to_string).collect();
        // `coffee.co.uk` has a two-label suffix; the API client can only
        // infer the last label, so the pipeline keeps the suffix it chose and
        // writes it back onto every row.
        let tld_by_domain: HashMap<String, String> = domains
            .iter()
            .map(|domain| (domain.to_string(), domain.tld().to_owned()))
            .collect();

        let prices = match self.prices.table().await {
            Ok(table) => table,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "could not load the public price table; checks may have no fallback price"
                );
                PriceTable::default()
            }
        };

        let mut to_check = Vec::new();
        for (name, delegation) in self.prefilter(&names).await {
            let tld = tld_by_domain.get(&name).cloned().unwrap_or_default();
            match delegation {
                Delegation::Delegated => {
                    let row = DomainResult::delegated(name, tld, now_epoch());
                    on_result(&row);
                }
                Delegation::NotDelegated => to_check.push(name),
                Delegation::Unknown { reason } => {
                    // Porkbun is the final authority. A resolver hiccup is
                    // not evidence of availability, and it is not evidence of
                    // delegation either, so the name goes on.
                    tracing::debug!(
                        domain = %name,
                        reason,
                        "NS lookup unknown; passing the name to Porkbun"
                    );
                    to_check.push(name);
                }
            }
        }

        if to_check.is_empty() {
            return Ok(());
        }

        let mut rows = Vec::new();
        for chunk in to_check.chunks(CHECK_BATCH) {
            on_running(chunk);
            rows.extend(self.checker.check(chunk.to_vec(), priority).await?);
        }
        for row in &mut rows {
            if let Some(tld) = tld_by_domain.get(&row.domain) {
                row.tld = tld.clone();
            }
            fill_from_price_table(row, &prices);
            on_result(row);
        }
        Ok(())
    }

    async fn prefilter(&self, names: &[String]) -> Vec<(String, Delegation)> {
        let semaphore = Arc::new(Semaphore::new(self.ns_concurrency));
        let mut set = JoinSet::new();
        for name in names {
            let ns = Arc::clone(&self.ns);
            let semaphore = Arc::clone(&semaphore);
            let metrics = Arc::clone(&self.ns_metrics);
            let name = name.clone();
            metrics.accepted();
            set.spawn(async move {
                let permit = semaphore.acquire_owned().await;
                metrics.started();
                let delegation = match permit {
                    Ok(_permit) => ns.check(&name).await,
                    Err(_) => Delegation::Unknown {
                        reason: "the NS concurrency limit closed".to_owned(),
                    },
                };
                metrics.finished();
                (name, delegation)
            });
        }

        let mut answers = HashMap::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((name, delegation)) => {
                    answers.insert(name, delegation);
                }
                Err(error) => {
                    self.ns_metrics.panicked();
                    tracing::warn!(error = %error, "an NS task panicked");
                }
            }
        }

        names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    answers.remove(name).unwrap_or(Delegation::Unknown {
                        reason: "the NS task returned no answer".to_owned(),
                    }),
                )
            })
            .collect()
    }
}

/// Fills a missing price from the public table.
///
/// A delegated row keeps its `NsDelegation` source: the point of that row is
/// that no Porkbun call happened. A row with any price from the check keeps
/// `PorkbunCheck` even when the other price came from the table.
fn fill_from_price_table(row: &mut DomainResult, table: &PriceTable) {
    if row.status == DomainStatus::Taken && row.price_source == PriceSource::NsDelegation {
        return;
    }
    let Some(entry) = table.get(&row.tld) else {
        return;
    };
    let mut filled = false;
    if row.registration.is_none() {
        row.registration = entry.registration;
        filled = true;
    }
    if row.renewal.is_none() {
        row.renewal = entry.renewal;
        filled = true;
    }
    if filled && row.price_source == PriceSource::None {
        row.price_source = PriceSource::PricingTable;
    }
}

/// Why a pipeline run stopped.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    /// The supplied base label is not a single valid label.
    #[error("invalid base name: {0}")]
    InvalidBase(#[from] DomainError),
    /// There is nothing to cross the base with.
    #[error("the lookup has no TLDs")]
    NoTlds,
    /// Porkbun failed.
    #[error("Porkbun check failed: {0}")]
    Check(#[from] ApiError),
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::sync::Mutex;

    use porkbun_core::Price;

    use super::*;

    #[derive(Default)]
    struct FakeChecker {
        calls: Mutex<Vec<(Vec<String>, Priority)>>,
        answer: Mutex<Option<Vec<DomainResult>>>,
    }

    #[async_trait]
    impl DomainChecker for FakeChecker {
        async fn check(
            &self,
            domains: Vec<String>,
            priority: Priority,
        ) -> Result<Vec<DomainResult>, ApiError> {
            self.calls
                .lock()
                .expect("uncontended")
                .push((domains.clone(), priority));
            if let Some(answer) = self.answer.lock().expect("uncontended").clone() {
                return Ok(answer);
            }
            Ok(domains
                .into_iter()
                .map(|domain| {
                    let tld = domain.rsplit_once('.').expect("tld").1.to_owned();
                    DomainResult::available(domain, tld, 1)
                })
                .collect())
        }
    }

    struct FakeNs {
        delegated: Vec<String>,
        unknown: Vec<String>,
    }

    #[async_trait]
    impl NsPrefilter for FakeNs {
        async fn check(&self, domain: &str) -> Delegation {
            if self.delegated.iter().any(|name| name == domain) {
                Delegation::Delegated
            } else if self.unknown.iter().any(|name| name == domain) {
                Delegation::Unknown {
                    reason: "SERVFAIL".to_owned(),
                }
            } else {
                Delegation::NotDelegated
            }
        }
    }

    struct FakePrices {
        table: PriceTable,
    }

    #[async_trait]
    impl PriceProvider for FakePrices {
        async fn table(&self) -> Result<PriceTable, ApiError> {
            Ok(self.table.clone())
        }
    }

    fn tlds() -> Vec<String> {
        ["com", "dev", "io"]
            .iter()
            .map(|tld| (*tld).to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_delegated_name_never_reaches_porkbun() {
        let checker = Arc::new(FakeChecker::default());
        let pipeline = Pipeline::new(
            checker.clone(),
            Arc::new(FakeNs {
                delegated: vec!["coffee.com".to_owned()],
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices {
                table: PriceTable::default(),
            }),
            2,
        );

        let mut rows = Vec::new();
        pipeline
            .run(
                "coffee",
                &tlds(),
                Priority::Interactive,
                |_| {},
                |row| rows.push(row.clone()),
            )
            .await
            .expect("pipeline");

        let checked = checker.calls.lock().expect("uncontended").clone();
        assert_eq!(checked.len(), 1);
        assert!(!checked[0].0.contains(&"coffee.com".to_owned()));
        assert_eq!(checked[0].0, ["coffee.dev", "coffee.io"]);

        let delegated = rows
            .iter()
            .find(|row| row.domain == "coffee.com")
            .expect("a delegated row");
        assert_eq!(delegated.status, DomainStatus::Taken);
        assert_eq!(delegated.price_source, PriceSource::NsDelegation);
    }

    #[tokio::test]
    async fn an_unknown_ns_answer_passes_the_name_to_porkbun() {
        let checker = Arc::new(FakeChecker::default());
        let pipeline = Pipeline::new(
            checker.clone(),
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: vec!["coffee.dev".to_owned()],
            }),
            Arc::new(FakePrices {
                table: PriceTable::default(),
            }),
            2,
        );

        pipeline
            .run("coffee", &tlds(), Priority::Interactive, |_| {}, |_| {})
            .await
            .expect("pipeline");
        let checked = checker.calls.lock().expect("uncontended").clone();
        assert!(checked[0].0.contains(&"coffee.dev".to_owned()));
    }

    #[tokio::test]
    async fn a_missing_check_price_is_filled_from_the_public_table() {
        let checker = Arc::new(FakeChecker::default());
        let mut table = PriceTable::default();
        table.pricing.insert(
            "com".to_owned(),
            porkbun_core::TldPrice {
                registration: Price::parse("9.73").ok(),
                renewal: Price::parse("10.73").ok(),
                transfer: None,
                special_type: None,
            },
        );
        let pipeline = Pipeline::new(
            checker,
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices { table }),
            2,
        );

        let mut rows = Vec::new();
        pipeline
            .run(
                "coffee",
                &["com".to_owned()],
                Priority::Batch,
                |_| {},
                |row| rows.push(row.clone()),
            )
            .await
            .expect("pipeline");

        assert_eq!(rows[0].registration.expect("registration").cents(), 973);
        assert_eq!(rows[0].renewal.expect("renewal").cents(), 1073);
        assert_eq!(rows[0].price_source, PriceSource::PricingTable);
    }

    #[tokio::test]
    async fn a_multi_label_suffix_keeps_its_full_tld() {
        let checker = Arc::new(FakeChecker::default());
        let mut table = PriceTable::default();
        table.pricing.insert(
            "co.uk".to_owned(),
            porkbun_core::TldPrice {
                registration: Price::parse("7.50").ok(),
                renewal: Price::parse("8.50").ok(),
                transfer: None,
                special_type: None,
            },
        );
        let pipeline = Pipeline::new(
            checker,
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices { table }),
            2,
        );

        let mut rows = Vec::new();
        pipeline
            .run(
                "coffee",
                &["co.uk".to_owned()],
                Priority::Interactive,
                |_| {},
                |row| rows.push(row.clone()),
            )
            .await
            .expect("pipeline");

        assert_eq!(rows[0].domain, "coffee.co.uk");
        assert_eq!(rows[0].tld, "co.uk");
        assert_eq!(rows[0].registration.expect("registration").cents(), 750);
    }

    #[tokio::test]
    async fn the_job_priority_reaches_the_porkbun_queue() {
        let checker = Arc::new(FakeChecker::default());
        let pipeline = Pipeline::new(
            checker.clone(),
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices {
                table: PriceTable::default(),
            }),
            2,
        );

        pipeline
            .run("coffee", &tlds(), Priority::Interactive, |_| {}, |_| {})
            .await
            .expect("pipeline");
        let calls = checker.calls.lock().expect("uncontended").clone();
        assert_eq!(calls[0].1, Priority::Interactive);
    }

    #[tokio::test]
    async fn the_batch_that_goes_to_porkbun_is_reported_before_the_call() {
        let checker = Arc::new(FakeChecker::default());
        let pipeline = Pipeline::new(
            checker,
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices {
                table: PriceTable::default(),
            }),
            2,
        );

        let mut batches = Vec::new();
        pipeline
            .run(
                "coffee",
                &tlds(),
                Priority::Interactive,
                |names| batches.push(names.to_vec()),
                |_| {},
            )
            .await
            .expect("pipeline");
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0], ["coffee.com", "coffee.dev", "coffee.io"]);
    }

    #[tokio::test]
    async fn an_invalid_base_name_fails_before_any_lookup() {
        let checker = Arc::new(FakeChecker::default());
        let pipeline = Pipeline::new(
            checker,
            Arc::new(FakeNs {
                delegated: Vec::new(),
                unknown: Vec::new(),
            }),
            Arc::new(FakePrices {
                table: PriceTable::default(),
            }),
            1,
        );
        let error = pipeline
            .run("coffee.com", &tlds(), Priority::Interactive, |_| {}, |_| {})
            .await
            .expect_err("a full domain is not a base label");
        assert!(matches!(error, PipelineError::InvalidBase(_)));
    }
}
