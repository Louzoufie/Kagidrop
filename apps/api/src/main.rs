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
use kagidrop_api::application::drop_service::{DropService, run_startup_recovery};
use kagidrop_api::application::state_coordinator::{DropStateCoordinator, current_unix_secs};
use kagidrop_api::domain::models::StorageBackend;
use kagidrop_api::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::{settlement_watcher::SettlementWatcher, ttl_sweeper::TtlSweeper};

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
    let state_coordinator = Arc::new(DropStateCoordinator::new(
        Arc::clone(&drop_repo),
        Arc::clone(&preimage_vault),
        config.can_reissue_enabled,
    ));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&blob_store),
            Arc::clone(&drop_repo),
            Arc::clone(&fiber_gateway),
            Arc::clone(&preimage_vault),
            Arc::clone(&state_coordinator),
        )
        .with_rebalance_lock(rebalance_lock),
    );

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

    let bind_addr = config.bind_addr.clone();
    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&config))
            .with_storage(blob_store, drop_repo)
            .with_drop_service(drop_service)
            .with_shutdown_rx(shutdown_rx),
    );

    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(bind_addr = %bind_addr, error = %err, "failed to bind TCP listener");
            let _ = shutdown_tx.send(true);
            let _ = tokio::join!(sweeper_handle, watcher_handle);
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

    if let Err(err) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    })
    .await
    {
        tracing::error!(error = %err, "HTTP server terminated with error");
        let _ = tokio::join!(sweeper_handle, watcher_handle);
        return ExitCode::FAILURE;
    }

    let _ = tokio::join!(sweeper_handle, watcher_handle);
    tracing::info!("kagidrop-api shutdown complete");
    ExitCode::SUCCESS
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
