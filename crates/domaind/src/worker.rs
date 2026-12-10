//! The background worker: claim a persisted job, run the pipeline, keep the
//! store up to date, then look for the next one.

use std::sync::Arc;

use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;

use crate::pipeline::Pipeline;
use crate::progress::Progress;
use crate::store::{CACHE_TTL_SECONDS, Job, JobState, Store};

use porkbun_core::{BaseName, DomainName, now_epoch};

/// The job consumer.
#[derive(Clone)]
pub struct Worker {
    store: Arc<Store>,
    pipeline: Arc<Pipeline>,
    notify: Arc<Notify>,
    progress: Arc<Progress>,
    max_concurrent: usize,
}

impl Worker {
    /// Builds a worker around the store, pipeline and wake-up signal.
    pub fn new(
        store: Arc<Store>,
        pipeline: Arc<Pipeline>,
        notify: Arc<Notify>,
        progress: Arc<Progress>,
        max_concurrent: usize,
    ) -> Self {
        Self {
            store,
            pipeline,
            notify,
            progress,
            max_concurrent: max_concurrent.max(1),
        }
    }

    /// Runs until `shutdown` flips or the sender drops.
    ///
    /// Jobs run concurrently, bounded by `max_concurrent`. That is what lets
    /// an interactive job reach the client queue while a batch job is still
    /// walking its TLDs; the queue itself gives the interactive checks their
    /// priority within the Porkbun budget.
    ///
    /// A job already in progress is allowed to finish: the pipeline's writes
    /// are idempotent, and abandoning it would leave a row marked running for
    /// the next restart to requeue anyway.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut running = JoinSet::new();
        // Separate slots, so a batch job cannot occupy the last one an
        // interactive lookup needs. Batch is the bounded resource; the
        // interactive cap still keeps a flood from spawning without limit.
        let batch_slots = Arc::new(Semaphore::new(self.max_concurrent));
        let interactive_slots = Arc::new(Semaphore::new(self.max_concurrent * 4));

        loop {
            while let Some(joined) = running.try_join_next() {
                if let Err(error) = joined {
                    tracing::error!(error = %error, "a job task panicked");
                }
            }
            if *shutdown.borrow() {
                break;
            }

            match self.store.claim_next() {
                Ok(Some(job)) => {
                    let slots = match job.priority {
                        porkbun_api::Priority::Interactive => Arc::clone(&interactive_slots),
                        porkbun_api::Priority::Batch => Arc::clone(&batch_slots),
                    };
                    let permit = match slots.acquire_owned().await {
                        Ok(permit) => permit,
                        Err(_) => break,
                    };
                    let worker = self.clone();
                    running.spawn(async move {
                        let _permit = permit;
                        worker.process(job).await;
                    });
                }
                Ok(None) => {
                    tokio::select! {
                        () = self.notify.notified() => {}
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
                            }
                        }
                        Some(joined) = running.join_next(), if !running.is_empty() => {
                            if let Err(error) = joined {
                                tracing::error!(error = %error, "a job task panicked");
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::error!(error = %error, "could not claim a job");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }

        // Let in-flight jobs finish. The HTTP server has already stopped
        // accepting requests, so nothing new is being enqueued.
        while let Some(joined) = running.join_next().await {
            if let Err(error) = joined {
                tracing::error!(error = %error, "a job task panicked");
            }
        }
        tracing::info!("job worker stopped");
    }

    async fn process(&self, job: Job) {
        tracing::info!(
            job = %job.id,
            base = %job.base,
            total = job.total,
            priority = job.priority.as_str(),
            "running a lookup"
        );
        let started = std::time::Instant::now();
        let now = now_epoch();
        let mut tlds = job.tlds.clone();

        // A name stored for any earlier job is reused until the cache expires.
        // The cache is keyed by the full name, so adding a suffix to a search
        // checks only the suffixes that are new or stale.
        if let Some(domains) = domain_names(&job.base, &job.tlds) {
            let names: Vec<String> = domains.iter().map(|(name, _)| name.clone()).collect();
            match self.store.cached_results(&names, now - CACHE_TTL_SECONDS) {
                Ok(cached) if !cached.is_empty() => {
                    let mut pending = Vec::with_capacity(domains.len());
                    for (name, tld) in domains {
                        if let Some(mut row) = cached.get(&name).cloned() {
                            row.reason = Some(cached_details(row.checked_at, now));
                            if let Err(error) = self.store.save_result(&job.id, &row) {
                                tracing::error!(
                                    job = %job.id,
                                    domain = %row.domain,
                                    error = %error,
                                    "could not persist a cached result"
                                );
                            }
                        } else {
                            pending.push(tld);
                        }
                    }
                    tracing::info!(
                        job = %job.id,
                        reused = job.tlds.len() - pending.len(),
                        pending = pending.len(),
                        "reused cached domain results"
                    );
                    tlds = pending;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        job = %job.id,
                        error = %error,
                        "could not read the result cache; checking every suffix"
                    );
                }
            }
        }

        let result = if tlds.is_empty() {
            Ok(())
        } else {
            self.pipeline
                .run(
                    &job.base,
                    &tlds,
                    job.priority,
                    |names| self.progress.set_running(&job.id, names),
                    |row| {
                        if let Err(error) = self.store.save_result(&job.id, row) {
                            tracing::error!(
                                job = %job.id,
                                domain = %row.domain,
                                error = %error,
                                "could not persist a result"
                            );
                        }
                    },
                )
                .await
        };
        self.progress.clear(&job.id);

        match result {
            Ok(()) => {
                if let Err(error) = self.store.finish(&job.id, JobState::Done, None) {
                    tracing::error!(job = %job.id, error = %error, "could not finish a job");
                }
                tracing::info!(
                    job = %job.id,
                    elapsed_ms = started.elapsed().as_millis(),
                    "lookup finished"
                );
            }
            Err(error) => {
                tracing::error!(job = %job.id, error = %error, "lookup failed");
                if let Err(store_error) =
                    self.store
                        .finish(&job.id, JobState::Failed, Some(error.to_string()))
                {
                    tracing::error!(
                        job = %job.id,
                        error = %store_error,
                        "could not record the failed job"
                    );
                }
            }
        }
    }
}

/// The full names a job would check, or `None` when a suffix is malformed.
///
/// A malformed suffix is left to the pipeline so the job fails with its
/// existing error instead of silently looking like a cache miss.
fn domain_names(base: &str, tlds: &[String]) -> Option<Vec<(String, String)>> {
    let base = BaseName::parse(base).ok()?;
    let mut domains = Vec::with_capacity(tlds.len());
    for tld in tlds {
        let domain = DomainName::new(base.clone(), tld).ok()?;
        domains.push((domain.to_string(), tld.clone()));
    }
    Some(domains)
}

/// The Details text for a cache hit, measured from the original check.
fn cached_details(checked_at: i64, now: i64) -> String {
    let elapsed = now.saturating_sub(checked_at).max(0);
    let hours = elapsed / 3_600;
    let minutes = (elapsed % 3_600) / 60;
    let hour_s = if hours == 1 { "" } else { "s" };
    let minute_s = if minutes == 1 { "" } else { "s" };
    format!("Cached from {hours} hour{hour_s}, {minutes} minute{minute_s} ago")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn cached_details_count_hours_and_minutes() {
        assert_eq!(
            cached_details(1_000, 1_000 + 5_400),
            "Cached from 1 hour, 30 minutes ago"
        );
        assert_eq!(
            cached_details(1_000, 1_000 + 61),
            "Cached from 0 hours, 1 minute ago"
        );
        assert_eq!(
            cached_details(1_000, 500),
            "Cached from 0 hours, 0 minutes ago"
        );
    }

    #[test]
    fn domain_names_keep_multi_label_suffixes() {
        let names =
            domain_names("coffee", &["com".to_owned(), "co.uk".to_owned()]).expect("valid names");
        assert_eq!(
            names,
            [
                ("coffee.com".to_owned(), "com".to_owned()),
                ("coffee.co.uk".to_owned(), "co.uk".to_owned()),
            ]
        );
        assert!(domain_names("coffee.com", &["com".to_owned()]).is_none());
    }
}
