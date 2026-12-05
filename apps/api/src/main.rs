//! `kagidrop-api` binary entrypoint enforcing startup invariants prior to HTTP bind (`AD-2`, `AD-5`).

use std::process::ExitCode;
use std::sync::Arc;

use kagidrop_api::adapters::{http::build_router, logging::init_json_tracing};
use kagidrop_api::application::config::AppConfig;

#[tokio::main]
async fn main() -> ExitCode {
    init_json_tracing();

    let config = match AppConfig::from_env() {
        Ok(cfg) => Arc::new(cfg),
        Err(err) => {
            tracing::error!(error = %err, "startup configuration validation failed; aborting before bind");
            eprintln!("kagidrop-api startup aborted: {err}");
            return ExitCode::FAILURE;
        }
    };

    let bind_addr = config.bind_addr.clone();
    let app = build_router(Arc::clone(&config));

    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(bind_addr = %bind_addr, error = %err, "failed to bind TCP listener");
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

    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        tracing::error!(error = %err, "HTTP server terminated with error");
        return ExitCode::FAILURE;
    }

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
