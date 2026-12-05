//! 7-day `drops` + local blob + `PreimageVault` TTL sweeper (`AD-9`, `AD-10`, `BLK-2`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::adapters::logging::redact_sensitive_text;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, StorageBackend};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};

pub const DEFAULT_TTL_SWEEP_INTERVAL_SECS: u64 = 3_600;

/// Summary of one `TtlSweeper::sweep_once` pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepReport {
    pub purged_drop_ids: Vec<DropId>,
    pub blobs_deleted: usize,
    pub blob_delete_errors: usize,
    /// Number of purged drops scrubbed from `PreimageVault` (when attached).
    pub vault_entries_purged: usize,
}

/// Periodic worker purging drops where `now_unix >= created_at + BLOB_TTL_SECS`.
///
/// Strictly deletes from SQLite `drops` (never touching `telemetry_counters` or other tables),
/// deletes matching local blobs under `STORAGE_BACKEND=local` (retrying transient blob failures
/// across cycles), and purges `PreimageVault` entries.
#[derive(Clone)]
pub struct TtlSweeper {
    repo: Arc<dyn DropRepository>,
    blob_store: Arc<dyn BlobStore>,
    vault: Option<Arc<dyn PreimageVault>>,
    fiber_gateway: Option<Arc<dyn FiberGateway>>,
    storage_backend: StorageBackend,
    blob_ttl_secs: u64,
    sweep_interval: Duration,
    pending_blob_deletes: Arc<Mutex<Vec<DropId>>>,
}

impl TtlSweeper {
    /// Creates a new `TtlSweeper` capping cadence to at most `DEFAULT_TTL_SWEEP_INTERVAL_SECS` (`3600s`)
    /// while scaling automatically down when `BLOB_TTL_SECS` is overridden for short `BLK-2` tests.
    #[must_use]
    pub fn new(
        repo: Arc<dyn DropRepository>,
        blob_store: Arc<dyn BlobStore>,
        storage_backend: StorageBackend,
        blob_ttl_secs: u64,
    ) -> Self {
        let interval_secs = (blob_ttl_secs / 2).clamp(1, DEFAULT_TTL_SWEEP_INTERVAL_SECS);
        Self {
            repo,
            blob_store,
            vault: None,
            fiber_gateway: None,
            storage_backend,
            blob_ttl_secs,
            sweep_interval: Duration::from_secs(interval_secs),
            pending_blob_deletes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Returns the configured background sweep cadence.
    #[must_use]
    pub fn sweep_interval(&self) -> Duration {
        self.sweep_interval
    }

    /// Attaches a `PreimageVault` so expired drops also purge any lingering unrevealed `K`.
    #[must_use]
    pub fn with_vault(mut self, vault: Arc<dyn PreimageVault>) -> Self {
        self.vault = Some(vault);
        self
    }

    /// Attaches a `FiberGateway` so active `Pending`/`Held` Hold Invoices are cancelled before purge.
    #[must_use]
    pub fn with_fiber_gateway(mut self, fiber_gateway: Arc<dyn FiberGateway>) -> Self {
        self.fiber_gateway = Some(fiber_gateway);
        self
    }

    /// Overrides the periodic sweep cadence (useful for deterministic worker tests).
    #[must_use]
    pub fn with_sweep_interval(mut self, sweep_interval: Duration) -> Self {
        self.sweep_interval = sweep_interval.max(Duration::from_millis(10));
        self
    }

    /// Executes a single deterministic TTL sweep at timestamp `now_unix`.
    pub async fn sweep_once(&self, now_unix: i64) -> Result<SweepReport, DomainError> {
        let ttl_secs = i64::try_from(self.blob_ttl_secs).unwrap_or(i64::MAX);
        let cutoff_created_at = now_unix.saturating_sub(ttl_secs);

        if let Some(gateway) = &self.fiber_gateway {
            let active_drops = self.repo.list_active_drops().await?;
            for drop_rec in active_drops
                .into_iter()
                .filter(|d| d.created_at <= cutoff_created_at)
            {
                if let Err(err) = gateway.seller_cancel_invoice(&drop_rec.payment_hash).await {
                    let scrubbed = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        drop_id = %drop_rec.drop_id,
                        error = %scrubbed,
                        "ttl_sweeper best-effort cancel_invoice failed before purge"
                    );
                }
            }
        }

        let purged_drop_ids = self.repo.purge_expired_drops(cutoff_created_at).await?;

        let mut blobs_deleted = 0usize;
        let mut blob_delete_errors = 0usize;
        let mut vault_entries_purged = 0usize;

        if self.storage_backend == StorageBackend::Local {
            let mut retry_queue = std::mem::take(&mut *self.pending_blob_deletes.lock().await);
            for drop_id in &purged_drop_ids {
                if !retry_queue.contains(drop_id) {
                    retry_queue.push(drop_id.clone());
                }
            }

            let mut failed_again = Vec::new();
            for drop_id in retry_queue {
                match self.blob_store.delete_drop_blobs(&drop_id).await {
                    Ok(()) => blobs_deleted += 1,
                    Err(err) => {
                        blob_delete_errors += 1;
                        let scrubbed = redact_sensitive_text(&err.to_string());
                        tracing::warn!(
                            drop_id = %drop_id,
                            error = %scrubbed,
                            "ttl_sweeper failed to delete local blobs for expired drop; queued for retry"
                        );
                        failed_again.push(drop_id);
                    }
                }
            }
            if !failed_again.is_empty() {
                let mut guard = self.pending_blob_deletes.lock().await;
                for drop_id in failed_again {
                    if !guard.contains(&drop_id) {
                        guard.push(drop_id);
                    }
                }
            }
        }

        if let Some(vault) = &self.vault {
            for drop_id in &purged_drop_ids {
                vault.remove(drop_id).await;
                vault_entries_purged += 1;
            }
        }

        if !purged_drop_ids.is_empty() || blobs_deleted > 0 || blob_delete_errors > 0 {
            tracing::info!(
                purged_count = purged_drop_ids.len(),
                blobs_deleted,
                blob_delete_errors,
                vault_entries_purged,
                "ttl_sweeper completed purge cycle"
            );
        }

        Ok(SweepReport {
            purged_drop_ids,
            blobs_deleted,
            blob_delete_errors,
            vault_entries_purged,
        })
    }

    /// Spawns the periodic background sweep loop until `shutdown` emits `true` or closes.
    pub fn spawn(self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(self.sweep_interval);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

            loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        if *shutdown.borrow() {
                            break;
                        }
                        if let Err(err) = self.sweep_once(current_unix_secs()).await {
                            let scrubbed = redact_sensitive_text(&err.to_string());
                            tracing::error!(error = %scrubbed, "ttl_sweeper cycle failed");
                        }
                    }
                }
            }
        })
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
