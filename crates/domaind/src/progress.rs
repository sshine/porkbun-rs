//! Which names a job has on the wire right now.
//!
//! Porkbun answers in batches, so a job is neither "all queued" nor "all
//! running". This tracker is an in-memory hint that lets the page show
//! "12 queued, 25 running" between polls. It is deliberately not persisted:
//! after a restart the job is requeued and the hint is rebuilt.

use std::collections::HashMap;
use std::sync::Mutex;

/// The running names per job id.
#[derive(Debug, Default)]
pub struct Progress {
    running: Mutex<HashMap<String, Vec<String>>>,
}

impl Progress {
    /// Records the names just handed to Porkbun.
    pub fn set_running(&self, job: &str, names: &[String]) {
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.insert(job.to_owned(), names.to_vec());
    }

    /// Forgets a job's running names.
    pub fn clear(&self, job: &str) {
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.remove(job);
    }

    /// How many names are in flight for a job.
    pub fn running(&self, job: &str) -> usize {
        let running = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.get(job).map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_names_are_counted_and_cleared() {
        let progress = Progress::default();
        assert_eq!(progress.running("job"), 0);
        progress.set_running("job", &["coffee.com".to_owned(), "coffee.dev".to_owned()]);
        assert_eq!(progress.running("job"), 2);
        progress.clear("job");
        assert_eq!(progress.running("job"), 0);
    }
}
