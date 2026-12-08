//! `kagidrop-api` binary entrypoint enforcing startup invariants prior to HTTP bind (`AD-1`, `AD-2`, `AD-5`).

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use kagidrop_api::adapters::{
    fnn_rpc::FnnRpcClient,
    http::{RouterDeps, build_router_with_deps},
    local_store::LocalBlobStore,
    logging::{init_json_tracing, redact_sensitive_text},
    r2_store::R2BlobStore,
    ram_vault::RamPreimageVault,
    sqlite::SqliteDropRepository,
};
use kagidrop_api::application::config::AppConfig;
use kagidrop_api::application::demo_registry::DemoDropRegistry;
use kagidrop_api::application::drop_service::{DropService, run_startup_recovery};
use kagidrop_api::application::state_coordinator::{DropStateCoordinator, current_unix_secs};
use kagidrop_api::application::telemetry_service::TelemetryService;
use kagidrop_api::domain::models::{RebalancerMode, StorageBackend};
use kagidrop_api::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::{
    GRACEFUL_SHUTDOWN_TIMEOUT, auto_rebalancer::AutoRebalancer,
    demo_bootstrapper::DemoBootstrapper, join_workers_with_timeout,
    settlement_watcher::SettlementWatcher, ttl_sweeper::TtlSweeper,
};

#[tokio::main]
async fn main() -> ExitCode {
    init_json_tracing();

    let config = match AppConfig::from_env() {
        Ok(cfg) => Arc::new(cfg),
        Err(err) => {
            let safe_err = redact_sensitive_text(&err.to_string());
            tracing::error!(error = %safe_err, "startup configuration validation failed; aborting before bind");
            eprintln!("kagidrop-api startup aborted: {safe_err}");
            return ExitCode::FAILURE;
        }
    };

    let drop_repo_concrete = match SqliteDropRepository::connect(&config.database_url).await {
        Ok(repo) => Arc::new(repo),
        Err(err) => {
            let safe_err = redact_sensitive_text(&err.to_string());
            tracing::error!(error = %safe_err, "SQLite initialization failed; aborting before bind");
            eprintln!("kagidrop-api startup aborted: {safe_err}");
            return ExitCode::FAILURE;
        }
    };
    let drop_repo: Arc<dyn DropRepository> = drop_repo_concrete;

    let blob_store: Arc<dyn BlobStore> = match config.storage_backend {
        StorageBackend::Local => {
            let local = LocalBlobStore::new(&config.local_storage_dir);
            if let Err(err) = local.ensure_root_dir().await {
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::error!(error = %safe_err, "local storage initialization failed; aborting before bind");
                eprintln!("kagidrop-api startup aborted: {safe_err}");
                return ExitCode::FAILURE;
            }
            Arc::new(local)
        }
        StorageBackend::R2 => match R2BlobStore::from_app_config(&config) {
            Ok(r2) => Arc::new(r2),
            Err(err) => {
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::error!(error = %safe_err, "R2 BlobStore initialization failed; aborting before bind");
                eprintln!("kagidrop-api startup aborted: {safe_err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let fiber_gateway: Arc<dyn FiberGateway> = match FnnRpcClient::from_app_config(&config) {
        Ok(client) => Arc::new(client),
        Err(err) => {
            let safe_err = redact_sensitive_text(&err.to_string());
            tracing::error!(error = %safe_err, "Fiber RPC client initialization failed; aborting before bind");
            eprintln!("kagidrop-api startup aborted: {safe_err}");
            return ExitCode::FAILURE;
        }
    };

    let preimage_vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let rebalance_lock = Arc::new(tokio::sync::RwLock::new(()));
    let demo_registry = Arc::new(DemoDropRegistry::new());
    let state_coordinator = Arc::new(
        DropStateCoordinator::new(
            Arc::clone(&drop_repo),
            Arc::clone(&preimage_vault),
            config.can_reissue_enabled,
        )
        .with_demo_registry(Arc::clone(&demo_registry)),
    );
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&blob_store),
            Arc::clone(&drop_repo),
            Arc::clone(&fiber_gateway),
            Arc::clone(&preimage_vault),
            Arc::clone(&state_coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock)),
    );
    let telemetry_service = Arc::new(TelemetryService::new(
        Arc::clone(&fiber_gateway),
        Arc::clone(&drop_repo),
        Arc::clone(&rebalance_lock),
        config.rebalancer_mode,
    ));

    match run_startup_recovery(
        &config,
        &drop_repo,
        &fiber_gateway,
        &preimage_vault,
        &state_coordinator,
        current_unix_secs(),
    )
    .await
    {
        Ok(report) => {
            tracing::info!(
                active_checked = report.active_checked,
                settled_recovered = report.settled_recovered,
                expired_orphans = report.expired_orphans,
                cancelled_reconciled = report.cancelled_reconciled,
                cancel_attempted = report.cancel_attempted,
                cancel_errors = report.cancel_errors,
                deferred_to_watcher = report.deferred_to_watcher,
                row_errors = report.row_errors,
                "startup orphan recovery completed before HTTP bind"
            );
        }
        Err(err) => {
            let safe_err = redact_sensitive_text(&err.to_string());
            tracing::error!(error = %safe_err, "startup orphan recovery failed; aborting before bind");
            eprintln!("kagidrop-api startup aborted: {safe_err}");
            return ExitCode::FAILURE;
        }
    }

    if let Err(err) = TelemetryService::clear_stale_running_status(&drop_repo).await {
        let safe_err = redact_sensitive_text(&err.to_string());
        tracing::warn!(error = %safe_err, "failed clearing stale rebalance Running status on startup");
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let watcher_handle = SettlementWatcher::new(
        Arc::clone(&config),
        Arc::clone(&drop_repo),
        Arc::clone(&fiber_gateway),
        Arc::clone(&preimage_vault),
        Arc::clone(&state_coordinator),
    )
    .spawn(shutdown_rx.clone());
    let sweeper_handle = TtlSweeper::new(
        Arc::clone(&drop_repo),
        Arc::clone(&blob_store),
        config.storage_backend,
        config.blob_ttl_secs,
    )
    .with_vault(Arc::clone(&preimage_vault))
    .with_fiber_gateway(Arc::clone(&fiber_gateway))
    .with_state_coordinator(Arc::clone(&state_coordinator))
    .spawn(shutdown_rx.clone());
    let demo_bootstrapper_handle = if config.demo_bootstrapper_enabled {
        Some(
            DemoBootstrapper::new(
                Arc::clone(&config),
                Arc::clone(&drop_repo),
                Arc::clone(&drop_service),
                Arc::clone(&state_coordinator),
            )
            .spawn(shutdown_rx.clone()),
        )
    } else {
        None
    };
    let auto_rebalancer_handle = if config.rebalancer_mode == RebalancerMode::Auto {
        Some(
            AutoRebalancer::new(
                Arc::clone(&fiber_gateway),
                Arc::clone(&drop_repo),
                Arc::clone(&rebalance_lock),
                Arc::clone(state_coordinator.transition_notifier()),
                config.rebalancer_mode,
                shutdown_rx.clone(),
            )
            .with_active_reset_tasks(telemetry_service.active_reset_tasks_handle())
            .spawn(),
        )
    } else {
        None
    };

    let bind_addr = config.bind_addr.clone();
    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&config))
            .with_storage(blob_store, drop_repo)
            .with_drop_service(drop_service)
            .with_telemetry_service(Arc::clone(&telemetry_service))
            .with_shutdown_rx(shutdown_rx),
    );

    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(bind_addr = %bind_addr, error = %err, "failed to bind TCP listener");
            let _ = shutdown_tx.send(true);
            join_workers(
                sweeper_handle,
                watcher_handle,
                demo_bootstrapper_handle,
                auto_rebalancer_handle,
                &telemetry_service,
            )
            .await;
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(
        bind_addr = %bind_addr,
        network_currency = %config.network_currency,
        storage_backend = ?config.storage_backend,
        rebalancer_mode = ?config.rebalancer_mode,
        "kagidrop-api listening"
    );

    let shutdown_tx_post = shutdown_tx.clone();
    let serve_res = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    })
    .await;

    let _ = shutdown_tx_post.send(true);
    join_workers(
        sweeper_handle,
        watcher_handle,
        demo_bootstrapper_handle,
        auto_rebalancer_handle,
        &telemetry_service,
    )
    .await;

    if let Err(err) = serve_res {
        tracing::error!(error = %err, "HTTP server terminated with error");
        return ExitCode::FAILURE;
    }

    tracing::info!("kagidrop-api shutdown complete");
    ExitCode::SUCCESS
}

async fn join_workers(
    sweeper_handle: tokio::task::JoinHandle<()>,
    watcher_handle: tokio::task::JoinHandle<()>,
    demo_bootstrapper_handle: Option<tokio::task::JoinHandle<()>>,
    auto_rebalancer_handle: Option<tokio::task::JoinHandle<()>>,
    telemetry_service: &TelemetryService,
) {
    let mut handles = vec![sweeper_handle, watcher_handle];
    if let Some(handle) = demo_bootstrapper_handle {
        handles.push(handle);
    }
    if let Some(handle) = auto_rebalancer_handle {
        handles.push(handle);
    }
    let _ = join_workers_with_timeout(handles, telemetry_service, GRACEFUL_SHUTDOWN_TIMEOUT).await;
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to install Ctrl+C signal handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to install SIGTERM signal handler");
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }

    tracing::info!("shutdown signal received; draining active connections");
}
