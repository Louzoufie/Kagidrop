//! Background workers (settlement watcher, demo bootstrapper, circular auto-rebalancer, 7-day TTL sweeper).

pub mod auto_rebalancer;
pub mod demo_bootstrapper;
mod demo_fixtures;
pub mod settlement_watcher;
pub mod ttl_sweeper;

use std::time::Duration;

use tokio::task::JoinHandle;

use crate::application::telemetry_service::TelemetryService;

/// Bounded graceful shutdown drain budget (safely inside Docker Compose's 30s stop grace period).
pub const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(25);

/// Awaits background workers and any tracked reset tasks up to `timeout`, aborting stragglers if exceeded.
pub async fn join_workers_with_timeout(
    handles: Vec<JoinHandle<()>>,
    telemetry_service: &TelemetryService,
    timeout: Duration,
) -> bool {
    let abort_handles: Vec<_> = handles.iter().map(JoinHandle::abort_handle).collect();
    let drained = tokio::time::timeout(timeout, async move {
        for handle in handles {
            let _ = handle.await;
        }
        telemetry_service.drain_pending_resets().await;
    })
    .await;

    match drained {
        Ok(()) => true,
        Err(_) => {
            for abort_handle in abort_handles {
                abort_handle.abort();
            }
            tracing::warn!(
                timeout_secs = timeout.as_secs(),
                "graceful worker shutdown timed out; aborted remaining background tasks"
            );
            false
        }
    }
}
