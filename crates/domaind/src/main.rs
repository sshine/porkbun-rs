//! The daemon binary: parse, validate, then serve.

mod api;
mod cli;
mod error;
mod pipeline;
mod progress;
mod store;
mod worker;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use porkbun_api::{Client, LimitUnit, Priority, QueueConfig, Rate, RateLimitConfig};
use porkbun_core::GtldList;
use porkbun_core::ns::NsConfig;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tracing_subscriber::EnvFilter;

use cli::Args;
use error::StartupError;
use pipeline::{DomainChecker, HickoryPrefilter, Pipeline, PriceProvider};
use progress::Progress;
use store::Store;
use worker::Worker;

fn main() -> ExitCode {
    let args = Args::parse();
    init_tracing(&args.log);

    if args.check_config {
        return match check_config(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                report(&error);
                ExitCode::FAILURE
            }
        };
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: starting tokio: {error}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(serve(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

fn init_tracing(filter: &str) {
    let subscriber = tracing_subscriber::fmt().with_env_filter(
        EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("domaind=info")),
    );
    let _ = subscriber.try_init();
}

/// What `--check-config` proves: the rate limits parse, the gTLD list loads,
/// and the credentials are not needed to answer.
fn check_config(args: &Args) -> Result<(), StartupError> {
    let _ = load_gtlds(args)?;
    let _ = rate_limits(args)?;
    let _ = queue_config(args);
    Ok(())
}

fn load_gtlds(args: &Args) -> Result<GtldList, StartupError> {
    match &args.gtlds {
        Some(path) => Ok(GtldList::from_file(path)?),
        None => Ok(GtldList::embedded()?),
    }
}

fn rate_limits(args: &Args) -> Result<RateLimitConfig, StartupError> {
    let rate = |limit: u32, window: u64, unit: LimitUnit| {
        Rate::new(limit, Duration::from_secs(window), unit)
            .map_err(|error| StartupError::RateLimit(error.to_string()))
    };
    Ok(RateLimitConfig {
        bulk: Some(rate(args.bulk_limit, args.bulk_window, LimitUnit::Domains)?),
        single: Some(rate(
            args.single_limit,
            args.single_window,
            LimitUnit::Requests,
        )?),
        // The sustained policy is off until Porkbun reports it.
        sustained: None,
        ns: Some(rate(
            args.ns_rate_limit,
            args.ns_rate_window,
            LimitUnit::Requests,
        )?),
        max_wait: Duration::from_secs(args.rate_limit_max_wait),
    })
}

fn queue_config(args: &Args) -> QueueConfig {
    QueueConfig {
        capacity: args.queue_capacity.max(1),
        linger: Duration::from_millis(args.queue_linger_ms),
        ..QueueConfig::default()
    }
}

async fn serve(args: &Args) -> Result<(), StartupError> {
    let gtlds = load_gtlds(args)?;
    if gtlds.len() > 250 {
        tracing::warn!(
            suffixes = gtlds.len(),
            "the gTLD list is large; a full lookup is a scanning-shaped workload and \
             can trip Porkbun's sustained-checking policy"
        );
    }
    let limits = rate_limits(args)?;
    let (api_key, secret_api_key) = match (&args.api_key, &args.secret_api_key) {
        (Some(api_key), Some(secret_api_key)) => (api_key, secret_api_key),
        _ => return Err(StartupError::MissingCredentials),
    };

    let store = Arc::new(Store::open(&args.database)?);
    let requeued = store.requeue_running().map_err(StartupError::Store)?;
    if requeued > 0 {
        tracing::info!(requeued, "requeued jobs interrupted by a restart");
    }
    store.ping().map_err(StartupError::Store)?;

    let client = Arc::new(
        Client::builder()
            .credentials(api_key.clone(), secret_api_key.clone())
            .rate_limits(limits)
            .max_retries(args.max_retries)
            .queue_config(queue_config(args))
            .build()?,
    );

    let ns_config = NsConfig {
        resolver_ips: args.dns_resolver.clone(),
        authoritative: args.ns_authoritative,
        retries: 2,
        ..NsConfig::default()
    };
    let prefilter =
        Arc::new(HickoryPrefilter::new(&ns_config, client.limiter()).map_err(StartupError::Api)?);
    let checker: Arc<dyn DomainChecker> = client.clone();
    let prices: Arc<dyn PriceProvider> = client.clone();
    let pipeline = Arc::new(Pipeline::new(
        checker,
        prefilter,
        prices,
        args.ns_concurrency,
    ));
    let ns_metrics = pipeline.ns_metrics();

    let notify = Arc::new(Notify::new());
    let progress = Arc::new(Progress::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let worker = Worker::new(
        Arc::clone(&store),
        pipeline,
        Arc::clone(&notify),
        Arc::clone(&progress),
        args.max_jobs,
    );
    let mut worker_handle = tokio::spawn(worker.run(shutdown_rx));

    let state = api::AppState {
        store: Arc::clone(&store),
        gtlds: Arc::new(gtlds),
        notify,
        client: Arc::clone(&client),
        progress,
        ns_metrics,
        started_at: porkbun_core::now_epoch(),
    };

    let listener = TcpListener::bind(&args.bind)
        .await
        .map_err(|source| StartupError::Io {
            context: format!("could not bind {}", args.bind),
            source,
        })?;
    let health_listener = TcpListener::bind(&args.health_bind)
        .await
        .map_err(|source| StartupError::Io {
            context: format!("could not bind {}", args.health_bind),
            source,
        })?;
    tracing::info!(
        bind = %args.bind,
        health = %args.health_bind,
        database = %args.database.display(),
        priority = ?Priority::Interactive,
        "serving"
    );

    // The chart probes the health port and the web proxies metrics on the
    // main port. Serving the same router on both is the least surprising way
    // to keep that true; the health port is not exposed by a Service.
    let health_handle = tokio::spawn({
        let app = api::router(state.clone());
        async move {
            if let Err(error) = axum::serve(health_listener, app).await {
                tracing::error!(error = %error, "health listener failed");
            }
        }
    });

    let result = axum::serve(listener, api::router(state))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .map_err(StartupError::Serve);

    health_handle.abort();
    if tokio::time::timeout(Duration::from_secs(60), &mut worker_handle)
        .await
        .is_err()
    {
        tracing::warn!("the job worker did not stop in time; aborting it");
        worker_handle.abort();
    }
    // Drain the request queue after the worker has stopped, so an in-flight
    // check is answered rather than abandoned.
    client.shutdown().await;

    result
}

/// Ctrl-C or SIGTERM: in-flight requests finish, then the process goes.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

/// Prints an error and everything underneath it, one indented line per cause.
fn report(error: &dyn std::error::Error) {
    eprintln!("error: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
}
