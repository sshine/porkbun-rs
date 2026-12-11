//! The web service binary: the Leptos bundle, the lookup API, and the health
//! listener.

mod api;
mod daemon;
mod error;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use porkbun_core::TldPool;
use tower_http::services::{ServeDir, ServeFile};
use tracing_subscriber::EnvFilter;

use api::AppState;
use daemon::DaemonClient;
use error::StartupError;

/// The web service.
#[derive(Parser)]
#[command(name = "domain-service", version, about)]
struct Args {
    /// Address for the public listener.
    #[arg(long, env = "DOMAIN_SERVICE_BIND", default_value = "0.0.0.0:8080")]
    bind: String,

    /// Address for health and metrics.
    #[arg(
        long,
        env = "DOMAIN_SERVICE_HEALTH_BIND",
        default_value = "0.0.0.0:9090"
    )]
    health_bind: String,

    /// The daemon's base URL.
    #[arg(
        long,
        env = "DOMAIN_SERVICE_DAEMON_URL",
        default_value = "http://domain-service-daemon:8080"
    )]
    daemon_url: String,

    /// The mounted suffix pool. Falls back to the embedded copy when omitted.
    #[arg(long, env = "DOMAIN_SERVICE_TLDS")]
    tlds: Option<PathBuf>,

    /// Directory holding index.html and the wasm bundle.
    #[arg(
        long,
        env = "DOMAIN_SERVICE_STATIC_ROOT",
        default_value = "/usr/share/domain-service"
    )]
    static_root: PathBuf,

    /// Tracing filter.
    #[arg(
        long,
        env = "DOMAIN_SERVICE_LOG",
        default_value = "domain_service=info,tower_http=warn"
    )]
    log: String,

    /// Parse and validate configuration, then exit without opening a socket.
    #[arg(long, env = "DOMAIN_SERVICE_CHECK_CONFIG")]
    check_config: bool,
}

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
        EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("domain_service=info")),
    );
    let _ = subscriber.try_init();
}

fn load_pool(args: &Args) -> Result<TldPool, StartupError> {
    match &args.tlds {
        Some(path) => Ok(TldPool::from_file(path)?),
        None => Ok(TldPool::embedded()?),
    }
}

fn check_config(args: &Args) -> Result<(), StartupError> {
    let _ = load_pool(args)?;
    let _ = DaemonClient::new(&args.daemon_url)?;
    if !args.static_root.is_dir() {
        return Err(StartupError::StaticRoot {
            path: args.static_root.display().to_string(),
        });
    }
    Ok(())
}

async fn serve(args: &Args) -> Result<(), StartupError> {
    let pool = load_pool(args)?;
    let daemon = DaemonClient::new(&args.daemon_url)?;
    if !args.static_root.is_dir() {
        return Err(StartupError::StaticRoot {
            path: args.static_root.display().to_string(),
        });
    }

    let state = AppState {
        pool: Arc::new(pool),
        daemon: daemon.clone(),
    };

    let index = args.static_root.join("index.html");
    let app = Router::new()
        .merge(api::router(state.clone()))
        .fallback_service(
            ServeDir::new(&args.static_root)
                .append_index_html_on_directories(true)
                .not_found_service(ServeFile::new(index)),
        )
        .layer(middleware::from_fn(no_store_static));

    let health = health_router(state);
    let listener = tokio::net::TcpListener::bind(&args.bind)
        .await
        .map_err(|source| StartupError::Io {
            context: format!("could not bind {}", args.bind),
            source,
        })?;
    let health_listener = tokio::net::TcpListener::bind(&args.health_bind)
        .await
        .map_err(|source| StartupError::Io {
            context: format!("could not bind {}", args.health_bind),
            source,
        })?;

    tracing::info!(
        bind = %args.bind,
        health = %args.health_bind,
        daemon = %args.daemon_url,
        "serving"
    );

    let health_handle = tokio::spawn(async move {
        if let Err(error) = axum::serve(health_listener, health).await {
            tracing::error!(error = %error, "health listener failed");
        }
    });

    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(StartupError::Serve);

    health_handle.abort();
    result
}

/// Static files must be revalidated or refetched: the bundle names are not
/// content-addressed, and the Nix store files carry a 1970 mtime.
async fn no_store_static(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

fn health_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(state): State<AppState>) -> Response {
    if state.daemon.healthy().await {
        (StatusCode::OK, "ready").into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the lookup daemon is not ready",
        )
            .into_response()
    }
}

async fn metrics(State(state): State<AppState>) -> Response {
    match state.daemon.metrics().await {
        Ok(text) => ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "could not fetch daemon metrics");
            (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"error": "the lookup daemon is unavailable"})),
            )
                .into_response()
        }
    }
}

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

fn report(error: &dyn std::error::Error) {
    eprintln!("error: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
}
