use std::io::{self, Write};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use gnom_api::{
    AppState, OidcConfig, OidcVerifier, RateLimitConfig, build_api_router, build_metrics_router,
    build_openapi,
};
use gnom_aws::{AwsAccountVerifier, AwsClientFactory, AwsCostExplorerSource};
use gnom_cli::config::AppConfig;
use gnom_cli::telemetry::init_telemetry;
use gnom_cli::worker::{WorkerContext, run_worker_loop};
use gnom_cost::CostService;
use gnom_db::{PoolConfig, connect_pool, run_migrations};
use secrecy::ExposeSecret;
use tokio::net::TcpListener;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Parser, Debug)]
#[command(
    name = "gnom",
    version,
    about = "gnom Cloud Cost Intelligence Platform"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Runs PostgreSQL migrations using MIGRATION_DATABASE_URL (or DATABASE_URL).
    Migrate,
    /// Runs the HTTP REST API and internal Prometheus metrics server.
    Api,
    /// Runs the durable PostgreSQL SKIP LOCKED background worker.
    Worker,
    /// Runs both the HTTP REST API and background worker in one process (local dev).
    All,
    /// Prints the OpenAPI 3.1 JSON specification deterministically to stdout.
    Openapi,
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    if matches!(cli.command, Commands::Openapi) {
        let spec = build_openapi();
        let json = serde_json::to_string_pretty(&spec)?;
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{json}")?;
        return Ok(());
    }

    let cfg = AppConfig::from_env()?;

    if matches!(cli.command, Commands::Migrate) {
        let telemetry = init_telemetry("gnom-migrate", cfg.otel_exporter_otlp_endpoint.as_deref())?;
        let url = cfg
            .migration_database_url
            .as_ref()
            .unwrap_or(&cfg.database_url);
        let pool = connect_pool(url.expose_secret(), &PoolConfig::default()).await?;
        run_migrations(&pool).await?;
        tracing::info!("database migrations completed successfully");
        pool.close().await;
        telemetry.shutdown();
        return Ok(());
    }

    let service_name = match cli.command {
        Commands::Api => "gnom-api",
        Commands::Worker => "gnom-worker",
        Commands::All => "gnom-all",
        Commands::Migrate | Commands::Openapi => "gnom",
    };
    let telemetry = init_telemetry(service_name, cfg.otel_exporter_otlp_endpoint.as_deref())?;
    tracing::info!(config = ?cfg, "starting gnom service");

    let db_pool = connect_pool(cfg.database_url.expose_secret(), &PoolConfig::default()).await?;
    let aws_factory = Arc::new(AwsClientFactory::from_env().await);
    let aws_verifier = Arc::new(AwsAccountVerifier::new(aws_factory.clone()));
    let billing_source = Arc::new(AwsCostExplorerSource::new(aws_factory));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("shutdown signal received; draining gracefully");
        let _ = shutdown_tx.send(true);
    });

    match cli.command {
        Commands::Api => {
            serve_api(
                &cfg,
                db_pool.clone(),
                aws_verifier,
                telemetry.prometheus.clone(),
                shutdown_rx,
            )
            .await?;
        }
        Commands::Worker => {
            let worker_ctx = WorkerContext {
                db_pool: db_pool.clone(),
                billing_source,
                account_verifier: aws_verifier,
                worker_id: format!("worker-{}", Uuid::new_v4()),
                lease_seconds: cfg.worker_lease_seconds,
                daily_ce_quota_per_account: cfg.daily_ce_quota_per_account,
            };
            run_worker_loop(worker_ctx, cfg.worker_concurrency, shutdown_rx).await?;
        }
        Commands::All => {
            let worker_ctx = WorkerContext {
                db_pool: db_pool.clone(),
                billing_source,
                account_verifier: aws_verifier.clone(),
                worker_id: format!("worker-{}", Uuid::new_v4()),
                lease_seconds: cfg.worker_lease_seconds,
                daily_ce_quota_per_account: cfg.daily_ce_quota_per_account,
            };
            let worker_rx = shutdown_rx.clone();
            let concurrency = cfg.worker_concurrency;
            let worker_task =
                tokio::spawn(
                    async move { run_worker_loop(worker_ctx, concurrency, worker_rx).await },
                );
            serve_api(
                &cfg,
                db_pool.clone(),
                aws_verifier,
                telemetry.prometheus.clone(),
                shutdown_rx,
            )
            .await?;
            let _ = worker_task.await;
        }
        Commands::Migrate | Commands::Openapi => unreachable!(),
    }

    db_pool.close().await;
    telemetry.shutdown();
    Ok(())
}

async fn serve_api(
    cfg: &AppConfig,
    db_pool: sqlx::PgPool,
    aws_verifier: Arc<dyn gnom_core::traits::AccountVerifier>,
    prometheus: metrics_exporter_prometheus::PrometheusHandle,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let oidc = Arc::new(
        OidcVerifier::new(OidcConfig {
            issuer_url: cfg.oidc_issuer_url.clone(),
            audience: cfg.oidc_audience.clone(),
            jwks_uri_override: cfg.oidc_jwks_uri.clone(),
        })
        .map_err(|e| format!("failed to initialize OIDC verifier: {}", e.detail))?,
    );

    let state = Arc::new(AppState {
        db_pool: db_pool.clone(),
        cost_service: CostService::new(db_pool),
        aws_verifier,
        oidc,
        host_aws_account_id: cfg.aws_host_account_id.clone(),
        max_concurrent_sync_jobs_per_tenant: cfg.max_concurrent_sync_jobs_per_tenant,
        daily_ce_quota_per_account: cfg.daily_ce_quota_per_account,
        prometheus: Some(prometheus),
    });

    let api_router = build_api_router(
        state.clone(),
        &cfg.cors_allowed_origins,
        RateLimitConfig {
            period_ms: cfg.rate_limit_period_ms,
            burst_size: cfg.rate_limit_burst,
        },
    );
    let metrics_router = build_metrics_router(state);

    let api_listener = TcpListener::bind(cfg.api_bind).await?;
    let metrics_listener = TcpListener::bind(cfg.metrics_bind).await?;
    tracing::info!(
        api_bind = %cfg.api_bind,
        metrics_bind = %cfg.metrics_bind,
        "HTTP API and internal metrics servers listening"
    );

    let mut api_shutdown = shutdown_rx.clone();
    let api_fut = axum::serve(api_listener, api_router).with_graceful_shutdown(async move {
        let _ = api_shutdown.changed().await;
    });
    let metrics_fut =
        axum::serve(metrics_listener, metrics_router).with_graceful_shutdown(async move {
            let _ = shutdown_rx.changed().await;
        });

    let (api_res, metrics_res) = tokio::join!(api_fut, metrics_fut);
    api_res?;
    metrics_res?;
    Ok(())
}
