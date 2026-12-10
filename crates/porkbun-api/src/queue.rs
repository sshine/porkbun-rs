//! The bounded, priority-aware request queue.
//!
//! Individual domains arrive from callers; the queue coalesces them into
//! batches of up to 25 and drives the limiter and the HTTP layer. Interactive
//! lookups are served before batch work, but a batch item older than
//! [`QueueConfig::starvation_grace`] is promoted, so a stream of interactive
//! lookups cannot starve a large job.
//!
//! The queue is the only place a batch is formed, which is what makes the
//! budget real: every caller goes through the same limiter and the same
//! batching window.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use porkbun_core::DomainResult;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::error::{Error, Result};
use crate::ratelimit::ObservedLimit;

/// The priority a lookup carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// A person is waiting on the web page.
    Interactive,
    /// A batch job queued by the daemon.
    Batch,
}

impl Priority {
    /// The stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Batch => "batch",
        }
    }

    /// Parses the stored spelling, defaulting to batch for an unknown value.
    pub fn from_db(value: &str) -> Self {
        match value {
            "interactive" => Self::Interactive,
            _ => Self::Batch,
        }
    }
}

/// The queue's shape.
#[derive(Debug, Clone)]
pub struct QueueConfig {
    /// How many commands may be waiting before `enqueue` applies backpressure.
    pub capacity: usize,
    /// Most names in one Porkbun request. The API's hard ceiling is 25.
    pub max_batch: usize,
    /// How long a partial batch waits for more names.
    pub linger: Duration,
    /// How long a batch item may wait before it is served ahead of
    /// interactive work.
    pub starvation_grace: Duration,
    /// How many interactive batches may be served consecutively before one
    /// batch batch.
    pub max_interactive_burst: u32,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            capacity: 1_024,
            max_batch: 25,
            linger: Duration::from_millis(50),
            starvation_grace: Duration::from_secs(30),
            max_interactive_burst: 8,
        }
    }
}

/// A point-in-time view of the queue.
#[derive(Debug, Clone, Serialize)]
pub struct QueueSnapshot {
    /// Work accepted but not yet answered.
    pub queued: u64,
    /// Requests currently on the wire.
    pub in_flight: u64,
    /// `429`s observed.
    pub throttled: u64,
    /// Domains answered.
    pub completed: u64,
    /// Domains that failed.
    pub failed: u64,
    /// Batches sent.
    pub batches: u64,
    /// Every configured rate bucket's current fill.
    #[serde(default)]
    pub limits: Vec<crate::ratelimit::BucketUsage>,
    /// The last rate-limit observation.
    pub last_limit: Option<ObservedLimit>,
}

/// Counters shared by the queue and the HTTP layer.
#[derive(Debug, Default)]
pub struct QueueMetrics {
    queued: AtomicU64,
    in_flight: AtomicU64,
    throttled: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    batches: AtomicU64,
}

impl QueueMetrics {
    /// Records a `429`.
    pub fn record_throttled(&self) {
        self.throttled.fetch_add(1, Ordering::Relaxed);
    }

    /// The counters, plus the limiter's last observation.
    pub fn snapshot(&self, last_limit: Option<ObservedLimit>) -> QueueSnapshot {
        QueueSnapshot {
            queued: self.queued.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            throttled: self.throttled.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            batches: self.batches.load(Ordering::Relaxed),
            limits: Vec::new(),
            last_limit,
        }
    }
}

/// The HTTP side of the queue, abstracted so the queue's ordering and
/// backpressure can be tested without a socket.
#[async_trait]
pub(crate) trait BulkChecker: Send + Sync {
    /// Checks a batch of 1..=25 names.
    async fn check_bulk(&self, domains: &[String]) -> Result<Vec<DomainResult>>;

    /// The largest batch the current limiter can admit.
    fn max_batch_size(&self) -> usize;

    /// The last rate-limit observation.
    fn last_limit(&self) -> Option<ObservedLimit>;
}

#[derive(Debug)]
struct Entry {
    domain: String,
    respond: oneshot::Sender<Result<DomainResult>>,
    enqueued: Instant,
}

enum Command {
    Check {
        domain: String,
        priority: Priority,
        respond: oneshot::Sender<Result<DomainResult>>,
    },
    Metrics {
        respond: oneshot::Sender<QueueSnapshot>,
    },
    Shutdown {
        respond: oneshot::Sender<()>,
    },
}

/// A handle to the queue actor.
#[derive(Clone)]
pub struct QueueHandle {
    tx: mpsc::Sender<Command>,
    metrics: Arc<QueueMetrics>,
    checker: Arc<dyn BulkChecker>,
    config: QueueConfig,
}

impl std::fmt::Debug for QueueHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueueHandle")
            .field("capacity", &self.config.capacity)
            .finish_non_exhaustive()
    }
}

impl QueueHandle {
    pub(crate) fn spawn(
        checker: Arc<dyn BulkChecker>,
        config: QueueConfig,
        metrics: Arc<QueueMetrics>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(config.capacity.max(1));
        let actor = Actor {
            rx,
            interactive: VecDeque::new(),
            batch: VecDeque::new(),
            checker: Arc::clone(&checker),
            config: config.clone(),
            metrics: Arc::clone(&metrics),
            interactive_burst: 0,
        };
        tokio::spawn(actor.run());
        Self {
            tx,
            metrics,
            checker,
            config,
        }
    }

    /// Enqueues one domain and returns the receiver for its answer.
    ///
    /// The send awaits channel capacity, which is the queue's backpressure:
    /// a producer that outruns the consumer waits rather than growing an
    /// unbounded in-memory list.
    pub(crate) async fn enqueue(
        &self,
        domain: String,
        priority: Priority,
    ) -> Result<oneshot::Receiver<Result<DomainResult>>> {
        let (respond, receiver) = oneshot::channel();
        self.metrics.queued.fetch_add(1, Ordering::Relaxed);
        match self
            .tx
            .send(Command::Check {
                domain,
                priority,
                respond,
            })
            .await
        {
            Ok(()) => Ok(receiver),
            Err(_) => {
                self.metrics.queued.fetch_sub(1, Ordering::Relaxed);
                Err(Error::QueueClosed)
            }
        }
    }

    /// Asks the actor to stop, draining pending work with [`Error::Shutdown`].
    pub async fn shutdown(&self) {
        let (respond, receiver) = oneshot::channel();
        if self.tx.send(Command::Shutdown { respond }).await.is_ok() {
            let _ = receiver.await;
        }
    }

    /// The current counters.
    pub async fn snapshot(&self) -> QueueSnapshot {
        let (respond, receiver) = oneshot::channel();
        if self.tx.send(Command::Metrics { respond }).await.is_err() {
            return self.metrics.snapshot(self.checker.last_limit());
        }
        receiver
            .await
            .unwrap_or_else(|_| self.metrics.snapshot(self.checker.last_limit()))
    }
}

struct Actor {
    rx: mpsc::Receiver<Command>,
    interactive: VecDeque<Entry>,
    batch: VecDeque<Entry>,
    checker: Arc<dyn BulkChecker>,
    config: QueueConfig,
    metrics: Arc<QueueMetrics>,
    interactive_burst: u32,
}

impl Actor {
    async fn run(mut self) {
        loop {
            if self.pending() == 0 {
                match self.rx.recv().await {
                    Some(command) => {
                        if !self.handle(command).await {
                            break;
                        }
                    }
                    None => break,
                }
                continue;
            }

            let limit = self.batch_limit();
            if self.pending() >= limit {
                self.flush().await;
                continue;
            }

            tokio::select! {
                command = self.rx.recv() => {
                    match command {
                        Some(command) => {
                            if !self.handle(command).await {
                                break;
                            }
                        }
                        None => {
                            self.drain(Error::Shutdown);
                            break;
                        }
                    }
                }
                () = tokio::time::sleep(self.config.linger) => {
                    self.flush().await;
                }
            }
        }
    }

    async fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Check {
                domain,
                priority,
                respond,
            } => {
                let entry = Entry {
                    domain,
                    respond,
                    enqueued: Instant::now(),
                };
                match priority {
                    Priority::Interactive => self.interactive.push_back(entry),
                    Priority::Batch => self.batch.push_back(entry),
                }
                true
            }
            Command::Metrics { respond } => {
                let _ = respond.send(self.metrics.snapshot(self.checker.last_limit()));
                true
            }
            Command::Shutdown { respond } => {
                self.drain(Error::Shutdown);
                let _ = respond.send(());
                false
            }
        }
    }

    fn pending(&self) -> usize {
        self.interactive.len() + self.batch.len()
    }

    fn batch_limit(&self) -> usize {
        self.config
            .max_batch
            .min(self.checker.max_batch_size())
            .max(1)
    }

    async fn flush(&mut self) {
        if self.pending() == 0 {
            return;
        }
        let limit = self.batch_limit();
        let oldest_batch = self.batch.front().map(|entry| entry.enqueued.elapsed());
        let serve_batch = !self.batch.is_empty()
            && (self.interactive.is_empty()
                || self.interactive_burst >= self.config.max_interactive_burst
                || oldest_batch.is_some_and(|age| age >= self.config.starvation_grace));

        let mut chosen = Vec::with_capacity(limit);
        if serve_batch {
            while chosen.len() < limit {
                match self.batch.pop_front() {
                    Some(entry) => chosen.push(entry),
                    None => break,
                }
            }
            self.interactive_burst = 0;
        } else {
            while chosen.len() < limit {
                match self.interactive.pop_front() {
                    Some(entry) => chosen.push(entry),
                    None => break,
                }
            }
            if !chosen.is_empty() {
                self.interactive_burst = self.interactive_burst.saturating_add(1);
            }
            while chosen.len() < limit {
                match self.batch.pop_front() {
                    Some(entry) => chosen.push(entry),
                    None => break,
                }
            }
        }

        if chosen.is_empty() {
            return;
        }

        self.metrics.in_flight.fetch_add(1, Ordering::Relaxed);
        self.metrics.batches.fetch_add(1, Ordering::Relaxed);
        let domains: Vec<String> = chosen.iter().map(|entry| entry.domain.clone()).collect();
        tracing::debug!(batch = domains.len(), "sending a Porkbun bulk check");

        match self.checker.check_bulk(&domains).await {
            Ok(rows) => {
                let mut by_domain: HashMap<String, DomainResult> = rows
                    .into_iter()
                    .map(|row| (row.domain.to_ascii_lowercase(), row))
                    .collect();
                for entry in chosen {
                    let key = entry.domain.to_ascii_lowercase();
                    let result = by_domain.remove(&key).unwrap_or_else(|| {
                        DomainResult::unknown(
                            entry.domain.clone(),
                            crate::types::tld_of(&entry.domain),
                            crate::now_epoch(),
                            "the bulk response did not mention this name",
                        )
                    });
                    self.metrics.completed.fetch_add(1, Ordering::Relaxed);
                    self.metrics.queued.fetch_sub(1, Ordering::Relaxed);
                    let _ = entry.respond.send(Ok(result));
                }
            }
            Err(error) => {
                self.metrics
                    .failed
                    .fetch_add(chosen.len() as u64, Ordering::Relaxed);
                for entry in chosen {
                    self.metrics.queued.fetch_sub(1, Ordering::Relaxed);
                    let _ = entry.respond.send(Err(error.clone()));
                }
            }
        }
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
    }

    fn drain(&mut self, error: Error) {
        for entry in self.interactive.drain(..).chain(self.batch.drain(..)) {
            self.metrics.queued.fetch_sub(1, Ordering::Relaxed);
            self.metrics.failed.fetch_add(1, Ordering::Relaxed);
            let _ = entry.respond.send(Err(error.clone()));
        }
    }
}

/// A helper for translating a fake checker's answers, used by tests.
#[cfg(test)]
pub(crate) fn available(domain: &str) -> DomainResult {
    DomainResult::available(domain.to_owned(), crate::types::tld_of(domain), 0)
}

/// A checker that records batches and answers every name available.
#[cfg(test)]
pub(crate) struct FakeChecker {
    pub batches: std::sync::Mutex<Vec<Vec<String>>>,
    pub delay: Option<Duration>,
    pub max_batch: usize,
    pub fail: bool,
}

#[cfg(test)]
impl Default for FakeChecker {
    fn default() -> Self {
        Self {
            batches: std::sync::Mutex::new(Vec::new()),
            delay: None,
            max_batch: 25,
            fail: false,
        }
    }
}

#[cfg(test)]
#[async_trait]
impl BulkChecker for FakeChecker {
    async fn check_bulk(&self, domains: &[String]) -> Result<Vec<DomainResult>> {
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        self.batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(domains.to_vec());
        if self.fail {
            return Err(Error::Invalid("fake failure".to_owned()));
        }
        Ok(domains.iter().map(|domain| available(domain)).collect())
    }

    fn max_batch_size(&self) -> usize {
        self.max_batch
    }

    fn last_limit(&self) -> Option<ObservedLimit> {
        None
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    fn handle<C: BulkChecker + 'static>(checker: Arc<C>, config: QueueConfig) -> QueueHandle {
        QueueHandle::spawn(checker, config, Arc::new(QueueMetrics::default()))
    }

    fn batches(checker: &FakeChecker) -> Vec<Vec<String>> {
        checker.batches.lock().expect("uncontended").clone()
    }

    #[tokio::test]
    async fn individual_checks_are_coalesced_into_one_batch() {
        let checker = Arc::new(FakeChecker::default());
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_millis(50),
                ..QueueConfig::default()
            },
        );

        let mut receivers = Vec::new();
        for name in ["coffee.com", "coffee.dev", "coffee.io"] {
            receivers.push(
                queue
                    .enqueue(name.to_owned(), Priority::Batch)
                    .await
                    .expect("enqueue"),
            );
        }
        for receiver in receivers {
            receiver.await.expect("answered").expect("result");
        }
        queue.shutdown().await;

        assert_eq!(
            batches(&checker),
            [vec![
                "coffee.com".to_owned(),
                "coffee.dev".to_owned(),
                "coffee.io".to_owned(),
            ]]
        );
    }

    #[tokio::test]
    async fn a_batch_never_exceeds_twenty_five() {
        let checker = Arc::new(FakeChecker::default());
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_millis(10),
                ..QueueConfig::default()
            },
        );

        let mut receivers = Vec::new();
        for i in 0..30 {
            receivers.push(
                queue
                    .enqueue(format!("name{i}.com"), Priority::Batch)
                    .await
                    .expect("enqueue"),
            );
        }
        for receiver in receivers {
            receiver.await.expect("answered").expect("result");
        }
        queue.shutdown().await;

        let batches = batches(&checker);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 25);
        assert_eq!(batches[1].len(), 5);
    }

    #[tokio::test]
    async fn interactive_work_is_served_before_batch_work() {
        let checker = Arc::new(FakeChecker::default());
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_millis(50),
                ..QueueConfig::default()
            },
        );

        let batch = queue
            .enqueue("batch.com".to_owned(), Priority::Batch)
            .await
            .expect("enqueue");
        let interactive = queue
            .enqueue("interactive.com".to_owned(), Priority::Interactive)
            .await
            .expect("enqueue");

        interactive.await.expect("answered").expect("result");
        batch.await.expect("answered").expect("result");
        queue.shutdown().await;

        let batches = batches(&checker);
        assert_eq!(batches[0][0], "interactive.com");
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_batch_item_is_promoted_past_interactive_work() {
        let checker = Arc::new(FakeChecker::default());
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_secs(1),
                starvation_grace: Duration::from_secs(5),
                max_interactive_burst: 1_000,
                ..QueueConfig::default()
            },
        );

        let batch = queue
            .enqueue("batch.com".to_owned(), Priority::Batch)
            .await
            .expect("enqueue");
        // Let the batch item age past the grace period without flushing.
        tokio::time::sleep(Duration::from_secs(6)).await;

        // Reaching the batch limit is what forces a flush; the aged batch
        // item must be the one served first.
        let mut interactive = Vec::new();
        for i in 0..25 {
            interactive.push(
                queue
                    .enqueue(format!("interactive{i}.com"), Priority::Interactive)
                    .await
                    .expect("enqueue"),
            );
        }

        batch.await.expect("answered").expect("result");
        for receiver in interactive {
            receiver.await.expect("answered").expect("result");
        }
        queue.shutdown().await;

        assert_eq!(batches(&checker)[0][0], "batch.com");
    }

    #[tokio::test]
    async fn shutdown_drains_pending_work_with_a_shutdown_error() {
        let checker = Arc::new(FakeChecker {
            delay: Some(Duration::from_millis(10)),
            ..FakeChecker::default()
        });
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_secs(60),
                ..QueueConfig::default()
            },
        );

        let pending = queue
            .enqueue("coffee.com".to_owned(), Priority::Batch)
            .await
            .expect("enqueue");
        queue.shutdown().await;
        let error = pending.await.expect("answered").expect_err("shutdown");
        assert!(error.is_shutdown());
    }

    #[tokio::test]
    async fn the_snapshot_counts_outstanding_work() {
        let checker = Arc::new(FakeChecker::default());
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                linger: Duration::from_millis(5),
                ..QueueConfig::default()
            },
        );
        let receiver = queue
            .enqueue("coffee.com".to_owned(), Priority::Interactive)
            .await
            .expect("enqueue");
        let snapshot = queue.snapshot().await;
        assert!(snapshot.queued >= 1);
        receiver.await.expect("answered").expect("result");
        let snapshot = queue.snapshot().await;
        assert_eq!(snapshot.completed, 1);
        assert_eq!(snapshot.queued, 0);
        queue.shutdown().await;
    }

    #[tokio::test]
    async fn a_full_channel_applies_backpressure_instead_of_growing() {
        // With the checker busy on one batch and a one-slot channel, the
        // third enqueue has nowhere to go and must wait for the consumer.
        let checker = Arc::new(FakeChecker {
            delay: Some(Duration::from_millis(100)),
            ..FakeChecker::default()
        });
        let queue = handle(
            Arc::clone(&checker),
            QueueConfig {
                capacity: 1,
                linger: Duration::from_millis(1),
                ..QueueConfig::default()
            },
        );

        let first = queue
            .enqueue("one.com".to_owned(), Priority::Batch)
            .await
            .expect("first fits");
        // Let the actor take the first command and start its slow call.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = queue
            .enqueue("two.com".to_owned(), Priority::Batch)
            .await
            .expect("the channel holds one");
        let third = tokio::time::timeout(
            Duration::from_millis(10),
            queue.enqueue("three.com".to_owned(), Priority::Batch),
        )
        .await;
        assert!(
            third.is_err(),
            "the bounded channel should have applied backpressure"
        );

        drop(first);
        drop(second);
        queue.shutdown().await;
    }
}
