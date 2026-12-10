//! Command-line arguments.
//!
//! Credentials arrive from the environment through SecretSpec. They are
//! deliberately not rendered in `--help` and never logged.

use std::net::IpAddr;
use std::path::PathBuf;

use clap::Parser;

/// The Porkbun lookup daemon.
#[derive(Parser)]
#[command(name = "domaind", version, about)]
pub struct Args {
    /// Address to listen on.
    #[arg(long, env = "DOMAIND_BIND", default_value = "0.0.0.0:8080")]
    pub bind: String,

    /// Address for the health listener used by Kubernetes probes.
    #[arg(long, env = "DOMAIND_HEALTH_BIND", default_value = "0.0.0.0:9090")]
    pub health_bind: String,

    /// SQLite database path.
    #[arg(
        long,
        env = "DOMAIND_DB",
        default_value = "/var/lib/domain-service/domain-service.db"
    )]
    pub database: PathBuf,

    /// The suffix list (text, or TOML for compatibility). Falls back to the
    /// embedded copy when omitted.
    #[arg(long, env = "DOMAIND_GTLDS")]
    pub gtlds: Option<PathBuf>,

    /// Porkbun API key. Supplied by SecretSpec.
    #[arg(long, env = "PORKBUN_API_KEY", hide_env_values = true)]
    pub api_key: Option<String>,

    /// Porkbun secret API key. Supplied by SecretSpec.
    #[arg(long, env = "PORKBUN_SECRET_API_KEY", hide_env_values = true)]
    pub secret_api_key: Option<String>,

    /// Recursive DNS resolvers, comma-separated.
    #[arg(
        long,
        env = "DOMAIND_DNS_RESOLVER",
        value_delimiter = ',',
        default_value = "1.1.1.1,8.8.8.8"
    )]
    pub dns_resolver: Vec<IpAddr>,

    /// Confirm a "no delegation" answer at the TLD's authoritative servers.
    #[arg(
        long,
        env = "DOMAIND_NS_AUTHORITATIVE",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub ns_authoritative: bool,

    /// Concurrent NS lookups.
    #[arg(long, env = "DOMAIND_NS_CONCURRENCY", default_value_t = 8)]
    pub ns_concurrency: usize,

    /// NS lookups permitted per window, counted in names.
    #[arg(long, env = "DOMAIND_NS_RATE_LIMIT", default_value_t = 30)]
    pub ns_rate_limit: u32,

    /// NS rate-limit window, in seconds.
    #[arg(long, env = "DOMAIND_NS_RATE_WINDOW", default_value_t = 1)]
    pub ns_rate_window: u64,

    /// Bulk availability budget, in domains.
    #[arg(long, env = "PORKBUN_BULK_LIMIT", default_value_t = 200)]
    pub bulk_limit: u32,

    /// Bulk availability window, in seconds.
    #[arg(long, env = "PORKBUN_BULK_WINDOW", default_value_t = 60)]
    pub bulk_window: u64,

    /// Single-check budget, in requests.
    #[arg(long, env = "PORKBUN_SINGLE_LIMIT", default_value_t = 10)]
    pub single_limit: u32,

    /// Single-check window, in seconds.
    #[arg(long, env = "PORKBUN_SINGLE_WINDOW", default_value_t = 10)]
    pub single_window: u64,

    /// Longest the local limiter will sleep for one call.
    #[arg(long, env = "PORKBUN_RATE_LIMIT_MAX_WAIT", default_value_t = 120)]
    pub rate_limit_max_wait: u64,

    /// Request retries after the first attempt.
    #[arg(long, env = "PORKBUN_MAX_RETRIES", default_value_t = 3)]
    pub max_retries: u32,

    /// Queue capacity before producers block.
    #[arg(long, env = "DOMAIND_QUEUE_CAPACITY", default_value_t = 1_024)]
    pub queue_capacity: usize,

    /// Jobs the worker runs concurrently. Interactive lookups get a slot as
    /// soon as one frees, and the client queue prioritises their checks.
    #[arg(long, env = "DOMAIND_MAX_CONCURRENT_JOBS", default_value_t = 4)]
    pub max_jobs: usize,

    /// How long a partial batch waits for more names, in milliseconds.
    #[arg(long, env = "DOMAIND_QUEUE_LINGER_MS", default_value_t = 50)]
    pub queue_linger_ms: u64,

    /// Tracing filter.
    #[arg(
        long,
        env = "DOMAIND_LOG",
        default_value = "domaind=info,porkbun_api=info,tower_http=warn"
    )]
    pub log: String,

    /// Parse and validate configuration, then exit without opening a socket.
    #[arg(long, env = "DOMAIND_CHECK_CONFIG")]
    pub check_config: bool,
}
