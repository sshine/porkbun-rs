//! The background worker: claim a persisted job, run the pipeline, keep the
//! store up to date, then look for the next one.

use std::sync::Arc;

use tokio::sync::{Notify, watch};

use crate::pipeline::Pipeline;
use crate::store::{Job, JobState, Store};

/// The job consumer.
pub struct Worker {
    store: Arc<Store>,
    pipeline: Arc<Pipeline>,
    notify: Arc<Notify>,
}

impl Worker {
    /// Builds a worker around the store, pipeline and wake-up signal.
    pub fn new(store: Arc<Store>, pipeline: Arc<Pipeline>, notify: Arc<Notify>) -> Self {
        Self {
            store,
            pipeline,
            notify,
        }
    }

    /// Runs until `shutdown` flips or the sender drops.
    ///
    /// A job already in progress is allowed to finish: the pipeline's writes
    /// are idempotent, and abandoning it would leave a row marked running for
    /// the next restart to requeue anyway.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        loop {
            match self.store.claim_next() {
                Ok(Some(job)) => self.process(job).await,
                Ok(None) => {
                    tokio::select! {
                        () = self.notify.notified() => {}
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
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
        let result = self
            .pipeline
            .run(&job.base, &job.tlds, job.priority, |row| {
                if let Err(error) = self.store.save_result(&job.id, row) {
                    tracing::error!(
                        job = %job.id,
                        domain = %row.domain,
                        error = %error,
                        "could not persist a result"
                    );
                }
            })
            .await;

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
