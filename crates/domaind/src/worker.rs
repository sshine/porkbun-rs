//! The background worker: claim a persisted job, run the pipeline, keep the
//! store up to date, then look for the next one.

use std::sync::Arc;

use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;

use crate::pipeline::Pipeline;
use crate::progress::Progress;
use crate::store::{Job, JobState, Store};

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
        let result = self
            .pipeline
            .run(
                &job.base,
                &job.tlds,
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
            .await;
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
