//! SQLite persistence for jobs and results.
//!
//! A job is written before it is queued and its state is persisted at every
//! transition, so a daemon restart finds it again. `running` jobs are put back
//! in `queued` on startup: a Porkbun availability check is a read, so replaying
//! one is safe and cheaper than losing the work.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use porkbun_api::Priority;
use porkbun_core::{DomainResult, DomainStatus, Price, PriceSource, now_epoch};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

/// A job's lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Persisted and waiting for a worker.
    Queued,
    /// A worker owns it.
    Running,
    /// Every candidate has a result.
    Done,
    /// The pipeline stopped with an error; partial results remain.
    Failed,
}

impl JobState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Parses a stored state, defaulting to failed for an unknown value.
    pub fn from_db(value: &str) -> Self {
        match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            _ => Self::Failed,
        }
    }
}

/// A persisted lookup job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    /// Opaque UUID.
    pub id: String,
    /// The base label the user supplied.
    pub base: String,
    /// The TLDs this job crossed it with.
    pub tlds: Vec<String>,
    /// Queued, running, done or failed.
    pub state: JobState,
    /// Interactive or batch.
    pub priority: Priority,
    /// Number of candidates.
    pub total: usize,
    /// Number of candidates with a stored result.
    pub completed: usize,
    /// The pipeline's error, when failed.
    pub error: Option<String>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub updated_at: i64,
}

/// A job and everything stored for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobView {
    /// The job.
    #[serde(flatten)]
    pub job: Job,
    /// Results produced so far.
    pub results: Vec<DomainResult>,
    /// Candidates the daemon has not started on.
    #[serde(default)]
    pub queued: usize,
    /// Candidates currently on the wire at Porkbun.
    #[serde(default)]
    pub running: usize,
}

/// The data to enqueue.
#[derive(Debug, Clone)]
pub struct NewJob {
    /// The base label.
    pub base: String,
    /// The TLDs to cross it with.
    pub tlds: Vec<String>,
    /// Interactive or batch.
    pub priority: Priority,
}

/// A saved search that a share link can reproduce.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedQuery {
    /// Opaque UUID used in the link.
    pub id: String,
    /// The base label.
    pub base: String,
    /// The selected suffixes.
    pub tlds: Vec<String>,
    /// The first-year slider position, 0–1000.
    pub first_pos: u16,
    /// The renewal slider position, 0–1000.
    pub renew_pos: u16,
    /// Unix seconds.
    pub created_at: i64,
}

/// The search to save behind a share link.
#[derive(Debug, Clone)]
pub struct NewSharedQuery {
    /// The base label.
    pub base: String,
    /// The selected suffixes.
    pub tlds: Vec<String>,
    /// The first-year slider position, 0–1000.
    pub first_pos: u16,
    /// The renewal slider position, 0–1000.
    pub renew_pos: u16,
}

/// Counts by state, for `/metrics`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct JobCounts {
    /// Jobs waiting.
    pub queued: u64,
    /// Jobs running.
    pub running: u64,
    /// Jobs finished.
    pub done: u64,
    /// Jobs that failed.
    pub failed: u64,
}

/// Seconds a batch job may wait behind interactive work before it is promoted.
const BATCH_STARVATION_GRACE: i64 = 30;

/// How long a stored domain result may answer a new lookup without a check.
pub const CACHE_TTL_SECONDS: i64 = 6 * 60 * 60;

/// A SQLite-backed store. Cheap to clone: clones share one connection behind
/// a mutex.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (or creates) a database file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        let conn = Connection::open(path).map_err(StoreError::Sqlite)?;
        Self::from_connection(conn)
    }

    /// An in-memory database, for tests.
    #[cfg(test)]
    pub fn in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory().map_err(StoreError::Sqlite)?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(StoreError::Sqlite)?;
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS jobs (
                id          TEXT PRIMARY KEY,
                base        TEXT NOT NULL,
                tlds        TEXT NOT NULL,
                state       TEXT NOT NULL,
                priority    TEXT NOT NULL,
                total       INTEGER NOT NULL,
                completed   INTEGER NOT NULL DEFAULT 0,
                error       TEXT,
                created_at  INTEGER NOT NULL,
                updated_at  INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS jobs_state_priority
                ON jobs(state, priority, created_at);
            CREATE TABLE IF NOT EXISTS results (
                job_id              TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                domain              TEXT NOT NULL,
                tld                 TEXT NOT NULL,
                status              TEXT NOT NULL,
                registration_cents  INTEGER,
                renewal_cents       INTEGER,
                price_source        TEXT NOT NULL,
                checked_at          INTEGER NOT NULL,
                reason              TEXT,
                PRIMARY KEY (job_id, domain)
            );
            CREATE TABLE IF NOT EXISTS shared_queries (
                id          TEXT PRIMARY KEY,
                base        TEXT NOT NULL,
                tlds        TEXT NOT NULL,
                first_pos   INTEGER NOT NULL,
                renew_pos   INTEGER NOT NULL,
                created_at  INTEGER NOT NULL
            );
            ",
        )
        .map_err(StoreError::Sqlite)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Persists a queued job.
    pub fn enqueue(&self, new: NewJob) -> Result<Job, StoreError> {
        let now = now_epoch();
        let job = Job {
            id: uuid::Uuid::new_v4().to_string(),
            base: new.base,
            total: new.tlds.len(),
            tlds: new.tlds,
            state: JobState::Queued,
            priority: new.priority,
            completed: 0,
            error: None,
            created_at: now,
            updated_at: now,
        };
        let tlds = serde_json::to_string(&job.tlds).map_err(StoreError::Json)?;
        self.conn()
            .execute(
                "INSERT INTO jobs
                 (id, base, tlds, state, priority, total, completed, error, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    job.id,
                    job.base,
                    tlds,
                    job.state.as_str(),
                    job.priority.as_str(),
                    i64::try_from(job.total).unwrap_or(i64::MAX),
                    i64::try_from(job.completed).unwrap_or(0),
                    job.error,
                    job.created_at,
                    job.updated_at,
                ],
            )
            .map_err(StoreError::Sqlite)?;
        Ok(job)
    }

    /// Saves the parameters a share link should reproduce.
    pub fn save_shared_query(&self, new: NewSharedQuery) -> Result<SharedQuery, StoreError> {
        let shared = SharedQuery {
            id: uuid::Uuid::new_v4().to_string(),
            base: new.base,
            tlds: new.tlds,
            first_pos: new.first_pos,
            renew_pos: new.renew_pos,
            created_at: now_epoch(),
        };
        let tlds = serde_json::to_string(&shared.tlds).map_err(StoreError::Json)?;
        self.conn()
            .execute(
                "INSERT INTO shared_queries
                 (id, base, tlds, first_pos, renew_pos, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    shared.id,
                    shared.base,
                    tlds,
                    i64::from(shared.first_pos),
                    i64::from(shared.renew_pos),
                    shared.created_at,
                ],
            )
            .map_err(StoreError::Sqlite)?;
        Ok(shared)
    }

    /// A saved search, or `None`.
    pub fn shared_query(&self, id: &str) -> Result<Option<SharedQuery>, StoreError> {
        self.conn()
            .query_row(
                "SELECT id, base, tlds, first_pos, renew_pos, created_at
                 FROM shared_queries WHERE id = ?1",
                params![id],
                |row| {
                    let tlds: String = row.get(2)?;
                    let first: i64 = row.get(3)?;
                    let renew: i64 = row.get(4)?;
                    Ok(SharedQuery {
                        id: row.get(0)?,
                        base: row.get(1)?,
                        tlds: serde_json::from_str(&tlds).unwrap_or_default(),
                        first_pos: u16::try_from(first).unwrap_or(0),
                        renew_pos: u16::try_from(renew).unwrap_or(0),
                        created_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(StoreError::Sqlite)
    }

    /// Claims the highest-priority queued job, moving it to `running`.
    ///
    /// Interactive jobs go first, but a batch job older than
    /// [`BATCH_STARVATION_GRACE`] is promoted: a steady stream of web lookups
    /// must not keep a queued batch job waiting forever.
    pub fn claim_next(&self) -> Result<Option<Job>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(StoreError::Sqlite)?;
        let batch_cutoff = now_epoch().saturating_sub(BATCH_STARVATION_GRACE);
        let job = tx
            .query_row(
                "SELECT id, base, tlds, state, priority, total, completed, error,
                        created_at, updated_at
                 FROM jobs
                 WHERE state = 'queued'
                 ORDER BY CASE
                     WHEN priority = 'batch' AND created_at <= ?1 THEN 0
                     WHEN priority = 'interactive' THEN 1
                     ELSE 2
                 END,
                 created_at ASC
                 LIMIT 1",
                params![batch_cutoff],
                row_to_job,
            )
            .optional()
            .map_err(StoreError::Sqlite)?;
        if let Some(job) = &job {
            tx.execute(
                "UPDATE jobs SET state = 'running', updated_at = ?1 WHERE id = ?2",
                params![now_epoch(), job.id],
            )
            .map_err(StoreError::Sqlite)?;
        }
        tx.commit().map_err(StoreError::Sqlite)?;
        Ok(job.map(|mut job| {
            job.state = JobState::Running;
            job
        }))
    }

    /// Stores or replaces one result and advances the job's count.
    pub fn save_result(&self, job_id: &str, result: &DomainResult) -> Result<(), StoreError> {
        let registration = result
            .registration
            .map(|price| i64::try_from(price.cents()).unwrap_or(i64::MAX));
        let renewal = result
            .renewal
            .map(|price| i64::try_from(price.cents()).unwrap_or(i64::MAX));
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(StoreError::Sqlite)?;
        tx.execute(
            "INSERT INTO results
             (job_id, domain, tld, status, registration_cents, renewal_cents,
              price_source, checked_at, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(job_id, domain) DO UPDATE SET
                tld = excluded.tld,
                status = excluded.status,
                registration_cents = excluded.registration_cents,
                renewal_cents = excluded.renewal_cents,
                price_source = excluded.price_source,
                checked_at = excluded.checked_at,
                reason = excluded.reason",
            params![
                job_id,
                result.domain,
                result.tld,
                result.status.as_str(),
                registration,
                renewal,
                result.price_source.as_str(),
                result.checked_at,
                result.reason,
            ],
        )
        .map_err(StoreError::Sqlite)?;
        tx.execute(
            "UPDATE jobs SET
                completed = (SELECT COUNT(*) FROM results WHERE job_id = ?1),
                updated_at = ?2
             WHERE id = ?1",
            params![job_id, now_epoch()],
        )
        .map_err(StoreError::Sqlite)?;
        tx.commit().map_err(StoreError::Sqlite)?;
        Ok(())
    }

    /// Marks a job done or failed.
    pub fn finish(
        &self,
        job_id: &str,
        state: JobState,
        error: Option<String>,
    ) -> Result<(), StoreError> {
        self.conn()
            .execute(
                "UPDATE jobs SET
                    state = ?1,
                    error = ?2,
                    completed = (SELECT COUNT(*) FROM results WHERE job_id = ?3),
                    updated_at = ?4
                 WHERE id = ?3",
                params![state.as_str(), error, job_id, now_epoch()],
            )
            .map_err(StoreError::Sqlite)?;
        Ok(())
    }

    /// Puts interrupted jobs back in the queue.
    pub fn requeue_running(&self) -> Result<usize, StoreError> {
        self.conn()
            .execute(
                "UPDATE jobs SET state = 'queued', error = NULL, updated_at = ?1
                 WHERE state = 'running'",
                params![now_epoch()],
            )
            .map_err(StoreError::Sqlite)
    }

    /// One job and its results, or `None`.
    pub fn get(&self, id: &str) -> Result<Option<JobView>, StoreError> {
        let conn = self.conn();
        let job = conn
            .query_row(
                "SELECT id, base, tlds, state, priority, total, completed, error,
                        created_at, updated_at
                 FROM jobs WHERE id = ?1",
                params![id],
                row_to_job,
            )
            .optional()
            .map_err(StoreError::Sqlite)?;
        let Some(job) = job else {
            return Ok(None);
        };
        let mut stmt = conn
            .prepare(
                "SELECT domain, tld, status, registration_cents, renewal_cents,
                        price_source, checked_at, reason
                 FROM results WHERE job_id = ?1 ORDER BY tld ASC, domain ASC",
            )
            .map_err(StoreError::Sqlite)?;
        let results = stmt
            .query_map(params![id], row_to_result)
            .map_err(StoreError::Sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::Sqlite)?;
        Ok(Some(JobView {
            job,
            results,
            queued: 0,
            running: 0,
        }))
    }

    /// The newest stored result per domain, for names checked at or after
    /// `since`.
    ///
    /// A cache hit crosses jobs: any earlier lookup of the same name is enough,
    /// so adding one suffix to a selection checks only that suffix. The caller
    /// decides how to label a hit; the row keeps its original `checked_at` so
    /// its age is still honest.
    pub fn cached_results(
        &self,
        domains: &[String],
        since: i64,
    ) -> Result<HashMap<String, DomainResult>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT domain, tld, status, registration_cents, renewal_cents,
                        price_source, checked_at, reason
                 FROM results
                 WHERE domain = ?1 AND checked_at >= ?2
                 ORDER BY checked_at DESC
                 LIMIT 1",
            )
            .map_err(StoreError::Sqlite)?;
        let mut cached = HashMap::new();
        for domain in domains {
            let row = stmt
                .query_row(params![domain, since], row_to_result)
                .optional()
                .map_err(StoreError::Sqlite)?;
            if let Some(row) = row {
                cached.insert(domain.clone(), row);
            }
        }
        Ok(cached)
    }

    /// Job counts by state.
    pub fn counts(&self) -> Result<JobCounts, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT state, COUNT(*) FROM jobs GROUP BY state")
            .map_err(StoreError::Sqlite)?;
        let rows = stmt
            .query_map([], |row| {
                let state: String = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok((state, count))
            })
            .map_err(StoreError::Sqlite)?;
        let mut counts = JobCounts::default();
        for row in rows {
            let (state, count) = row.map_err(StoreError::Sqlite)?;
            let count = u64::try_from(count).unwrap_or(0);
            match JobState::from_db(&state) {
                JobState::Queued => counts.queued = count,
                JobState::Running => counts.running = count,
                JobState::Done => counts.done = count,
                JobState::Failed => counts.failed = count,
            }
        }
        Ok(counts)
    }

    /// A liveness/readiness probe for the database.
    pub fn ping(&self) -> Result<(), StoreError> {
        self.conn()
            .query_row("SELECT 1", [], |_| Ok(()))
            .map_err(StoreError::Sqlite)
    }

    /// The most recently created jobs, for diagnostics.
    pub fn recent(&self, limit: usize) -> Result<Vec<Job>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, base, tlds, state, priority, total, completed, error,
                        created_at, updated_at
                 FROM jobs ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(StoreError::Sqlite)?;
        let rows = stmt
            .query_map(params![i64::try_from(limit).unwrap_or(50)], row_to_job)
            .map_err(StoreError::Sqlite)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::Sqlite)
    }
}

fn row_to_job(row: &Row<'_>) -> rusqlite::Result<Job> {
    let tlds: String = row.get(2)?;
    let state: String = row.get(3)?;
    let priority: String = row.get(4)?;
    let total: i64 = row.get(5)?;
    let completed: i64 = row.get(6)?;
    Ok(Job {
        id: row.get(0)?,
        base: row.get(1)?,
        tlds: serde_json::from_str(&tlds).unwrap_or_default(),
        state: JobState::from_db(&state),
        priority: Priority::from_db(&priority),
        total: usize::try_from(total).unwrap_or(0),
        completed: usize::try_from(completed).unwrap_or(0),
        error: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn row_to_result(row: &Row<'_>) -> rusqlite::Result<DomainResult> {
    let status: String = row.get(2)?;
    let registration: Option<i64> = row.get(3)?;
    let renewal: Option<i64> = row.get(4)?;
    let source: String = row.get(5)?;
    let status = match status.as_str() {
        "available" => DomainStatus::Available,
        "taken" => DomainStatus::Taken,
        "invalid" => DomainStatus::Invalid,
        _ => DomainStatus::Unknown,
    };
    let price_source = match source.as_str() {
        "porkbun_check" => PriceSource::PorkbunCheck,
        "pricing_table" => PriceSource::PricingTable,
        "ns_delegation" => PriceSource::NsDelegation,
        _ => PriceSource::None,
    };
    Ok(DomainResult {
        domain: row.get(0)?,
        tld: row.get(1)?,
        status,
        registration: registration
            .and_then(|cents| u64::try_from(cents).ok())
            .map(Price::from_cents),
        renewal: renewal
            .and_then(|cents| u64::try_from(cents).ok())
            .map(Price::from_cents),
        price_source,
        checked_at: row.get(6)?,
        reason: row.get(7)?,
    })
}

/// A storage failure.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite failed.
    #[error("database error")]
    Sqlite(#[source] rusqlite::Error),
    /// A JSON column could not be encoded or decoded.
    #[error("could not encode or decode a JSON column")]
    Json(#[source] serde_json::Error),
    /// A directory could not be created.
    #[error("could not create {path}")]
    Io {
        /// The path that failed.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::collections::BTreeMap;

    use super::*;

    fn result(domain: &str) -> DomainResult {
        DomainResult {
            domain: domain.to_owned(),
            tld: domain.rsplit_once('.').expect("tld").1.to_owned(),
            status: DomainStatus::Available,
            registration: Some(Price::parse("9.73").expect("price")),
            renewal: Some(Price::parse("10.73").expect("price")),
            price_source: PriceSource::PorkbunCheck,
            checked_at: 1,
            reason: None,
        }
    }

    fn job(base: &str, priority: Priority) -> NewJob {
        NewJob {
            base: base.to_owned(),
            tlds: vec!["com".to_owned(), "dev".to_owned()],
            priority,
        }
    }

    #[test]
    fn a_job_survives_a_round_trip() {
        let store = Store::in_memory().expect("store");
        let job = store
            .enqueue(job("coffee", Priority::Interactive))
            .expect("enqueue");
        let claimed = store.claim_next().expect("claim").expect("a job");
        assert_eq!(claimed.id, job.id);
        assert_eq!(claimed.state, JobState::Running);

        store
            .save_result(&job.id, &result("coffee.com"))
            .expect("save");
        store
            .save_result(&job.id, &result("coffee.dev"))
            .expect("save");
        store.finish(&job.id, JobState::Done, None).expect("finish");

        let view = store.get(&job.id).expect("get").expect("a job");
        assert_eq!(view.job.state, JobState::Done);
        assert_eq!(view.job.completed, 2);
        assert_eq!(view.results.len(), 2);
        assert_eq!(view.results[0].registration.expect("price").cents(), 973);
    }

    #[test]
    fn interactive_jobs_are_claimed_first() {
        let store = Store::in_memory().expect("store");
        store
            .enqueue(job("batch", Priority::Batch))
            .expect("enqueue");
        let interactive = store
            .enqueue(job("interactive", Priority::Interactive))
            .expect("enqueue");
        let claimed = store.claim_next().expect("claim").expect("a job");
        assert_eq!(claimed.id, interactive.id);
        assert_eq!(claimed.priority, Priority::Interactive);
    }

    #[test]
    fn an_old_batch_job_is_promoted_past_interactive_work() {
        let store = Store::in_memory().expect("store");
        let batch = store
            .enqueue(job("batch", Priority::Batch))
            .expect("enqueue");
        // Age the batch job past the starvation grace.
        store
            .conn()
            .execute(
                "UPDATE jobs SET created_at = created_at - 31 WHERE id = ?1",
                params![batch.id],
            )
            .expect("age the batch job");
        store
            .enqueue(job("interactive", Priority::Interactive))
            .expect("enqueue");
        let claimed = store.claim_next().expect("claim").expect("a job");
        assert_eq!(claimed.id, batch.id);
        assert_eq!(claimed.priority, Priority::Batch);
    }

    #[test]
    fn interrupted_jobs_are_requeued() {
        let store = Store::in_memory().expect("store");
        store
            .enqueue(job("coffee", Priority::Batch))
            .expect("enqueue");
        store.claim_next().expect("claim").expect("a job");
        assert_eq!(store.requeue_running().expect("requeue"), 1);
        let claimed = store.claim_next().expect("claim").expect("a job");
        assert_eq!(claimed.state, JobState::Running);
    }

    #[test]
    fn a_shared_query_round_trips() {
        let store = Store::in_memory().expect("store");
        let shared = store
            .save_shared_query(NewSharedQuery {
                base: "coffee".to_owned(),
                tlds: vec!["com".to_owned(), "dev".to_owned()],
                first_pos: 640,
                renew_pos: 1_000,
            })
            .expect("save");
        let found = store
            .shared_query(&shared.id)
            .expect("read")
            .expect("a share");
        assert!(uuid::Uuid::parse_str(&shared.id).is_ok());
        assert_eq!(found.base, "coffee");
        assert_eq!(found.tlds, ["com", "dev"]);
        assert_eq!(found.first_pos, 640);
        assert_eq!(found.renew_pos, 1_000);
        assert!(store.shared_query("missing").expect("read").is_none());
    }

    #[test]
    fn counts_reflect_the_state_transitions() {
        let store = Store::in_memory().expect("store");
        let job = store
            .enqueue(job("coffee", Priority::Batch))
            .expect("enqueue");
        assert_eq!(store.counts().expect("counts").queued, 1);
        store.claim_next().expect("claim");
        assert_eq!(store.counts().expect("counts").running, 1);
        store
            .finish(&job.id, JobState::Failed, Some("boom".to_owned()))
            .expect("finish");
        let counts = store.counts().expect("counts");
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.queued, 0);
    }

    #[test]
    fn a_file_database_reopens_with_its_jobs() {
        let dir =
            std::env::temp_dir().join(format!("domain-service-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("domain-service.db");
        let job = {
            let store = Store::open(&path).expect("open");
            store
                .enqueue(job("coffee", Priority::Batch))
                .expect("enqueue")
        };
        let store = Store::open(&path).expect("reopen");
        let view = store.get(&job.id).expect("get").expect("a job");
        assert_eq!(view.job.base, "coffee");
        assert_eq!(view.job.state, JobState::Queued);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn result_reasons_and_invalid_rows_round_trip() {
        let store = Store::in_memory().expect("store");
        let job = store
            .enqueue(job("coffee", Priority::Batch))
            .expect("enqueue");
        let row = DomainResult::invalid("coffee.xn--bad", "xn--bad", 1, "Unsupported TLD");
        store.save_result(&job.id, &row).expect("save");
        let view = store.get(&job.id).expect("get").expect("a job");
        assert_eq!(view.results[0].status, DomainStatus::Invalid);
        assert_eq!(view.results[0].reason.as_deref(), Some("Unsupported TLD"));
    }

    #[test]
    fn cached_results_use_the_newest_row_inside_the_window() {
        let store = Store::in_memory().expect("store");
        let first = store
            .enqueue(job("coffee", Priority::Interactive))
            .expect("enqueue");
        let second = store
            .enqueue(job("coffee", Priority::Interactive))
            .expect("enqueue");
        store
            .save_result(
                &first.id,
                &DomainResult {
                    checked_at: 100,
                    ..result("coffee.com")
                },
            )
            .expect("save");
        store
            .save_result(
                &second.id,
                &DomainResult {
                    checked_at: 200,
                    ..result("coffee.com")
                },
            )
            .expect("save");

        let cached = store
            .cached_results(&["coffee.com".to_owned()], 150)
            .expect("cache");
        assert_eq!(cached["coffee.com"].checked_at, 200);

        let expired = store
            .cached_results(&["coffee.com".to_owned()], 250)
            .expect("cache");
        assert!(expired.is_empty());
    }

    #[test]
    fn a_result_map_can_be_sorted_by_tld() {
        let store = Store::in_memory().expect("store");
        let job = store
            .enqueue(job("coffee", Priority::Batch))
            .expect("enqueue");
        for name in ["coffee.dev", "coffee.com"] {
            store.save_result(&job.id, &result(name)).expect("save");
        }
        let view = store.get(&job.id).expect("get").expect("a job");
        let by_tld: BTreeMap<_, _> = view
            .results
            .iter()
            .map(|row| (row.tld.as_str(), row.domain.as_str()))
            .collect();
        assert_eq!(by_tld.get("com"), Some(&"coffee.com"));
    }
}
