//! 7-day `drops` + local blob + `PreimageVault` TTL sweeper (`AD-9`, `AD-10`, `BLK-2`).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::state_coordinator::{
    DropStateCoordinator, StateTransitionRequest, current_unix_secs, normalize_preimage_hex,
};
use crate::domain::crypto::sha256_hex;
use crate::domain::error::DomainError;
use crate::domain::models::{
    DropId, DropRecord, DropStatus, FiberInvoiceStatus, StorageBackend,
};
use crate::domain::ports::{
    BlobStore, CounterDelta, DropRepository, FiberGateway, PreimageVault,
};

pub const DEFAULT_TTL_SWEEP_INTERVAL_SECS: u64 = 3_600;
const TTL_GATEWAY_TIMEOUT: Duration = Duration::from_secs(3);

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
    state_coordinator: Option<Arc<DropStateCoordinator>>,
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
            state_coordinator: None,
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

    /// Attaches a `FiberGateway` so active `Pending`/`Held` Hold Invoices are reconciled before purge.
    #[must_use]
    pub fn with_fiber_gateway(mut self, fiber_gateway: Arc<dyn FiberGateway>) -> Self {
        self.fiber_gateway = Some(fiber_gateway);
        self
    }

    /// Attaches [`DropStateCoordinator`] so pre-purge invoice reconciliation acquires each drop's
    /// per-drop `lifecycle_lock` and commits final telemetry counters atomically via CAS.
    #[must_use]
    pub fn with_state_coordinator(mut self, state_coordinator: Arc<DropStateCoordinator>) -> Self {
        self.state_coordinator = Some(state_coordinator);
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

        if self.fiber_gateway.is_some() || self.state_coordinator.is_some() {
            let active_drops = self.repo.list_active_drops().await?;
            for drop_rec in active_drops
                .into_iter()
                .filter(|d| d.created_at <= cutoff_created_at)
            {
                self.reconcile_expiring_drop(drop_rec, now_unix).await?;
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

    async fn reconcile_expiring_drop(
        &self,
        initial: DropRecord,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        let coord_lock: Option<(&Arc<DropStateCoordinator>, OwnedMutexGuard<()>)> =
            if let Some(coord) = &self.state_coordinator {
                Some((coord, coord.acquire_lifecycle_lock(&initial.drop_id).await))
            } else {
                None
            };

        let fresh = if coord_lock.is_some() {
            let Some(record) = self.repo.get_drop(&initial.drop_id).await? else {
                return Ok(());
            };
            if !matches!(record.status, DropStatus::Pending | DropStatus::Held) {
                return Ok(());
            }
            record
        } else {
            initial
        };

        let Some(gateway) = &self.fiber_gateway else {
            if let Some((coord, guard)) = &coord_lock {
                let counter_delta = if fresh.status == DropStatus::Held {
                    CounterDelta::AutoRefund
                } else {
                    CounterDelta::None
                };
                if let Err(err) = coord
                    .commit_transition_locked(
                        guard,
                        StateTransitionRequest {
                            drop_id: fresh.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending, DropStatus::Held],
                            new_status: DropStatus::Expired,
                            settled_preimage_hex: None,
                            counter_delta,
                            updated_at: now_unix,
                        },
                    )
                    .await
                {
                    let scrubbed = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        drop_id = %fresh.drop_id,
                        error = %scrubbed,
                        "ttl_sweeper failed to commit pre-purge Expired status"
                    );
                }
            }
            return Ok(());
        };

        let invoice_res = tokio::time::timeout(
            TTL_GATEWAY_TIMEOUT,
            gateway.seller_get_invoice(&fresh.payment_hash),
        )
        .await;

        match invoice_res {
            Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Paid => {
                self.reconcile_paid_before_purge(gateway, coord_lock.as_ref(), &fresh, now_unix)
                    .await;
                return Ok(());
            }
            Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Received => {
                self.cancel_invoice_best_effort(gateway, &fresh).await;
                if let Some((coord, guard)) = &coord_lock {
                    self.commit_expiry_with_delta(
                        coord,
                        guard,
                        &fresh,
                        DropStatus::Expired,
                        CounterDelta::AutoRefund,
                        now_unix,
                    )
                    .await;
                }
                return Ok(());
            }
            Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Cancelled => {
                if let Some((coord, guard)) = &coord_lock {
                    let delta = if fresh.status == DropStatus::Held {
                        CounterDelta::AutoRefund
                    } else {
                        CounterDelta::None
                    };
                    self.commit_expiry_with_delta(
                        coord,
                        guard,
                        &fresh,
                        DropStatus::Cancelled,
                        delta,
                        now_unix,
                    )
                    .await;
                }
                return Ok(());
            }
            Ok(Ok(_open_or_expired)) => {}
            Ok(Err(err)) => {
                let scrubbed = redact_sensitive_text(&err.to_string());
                tracing::debug!(
                    drop_id = %fresh.drop_id,
                    error = %scrubbed,
                    "ttl_sweeper seller_get_invoice unavailable before purge; falling back to best-effort cancel"
                );
            }
            Err(_) => {
                tracing::warn!(
                    drop_id = %fresh.drop_id,
                    "ttl_sweeper seller_get_invoice timed out before purge; falling back to best-effort cancel"
                );
            }
        }

        self.cancel_invoice_best_effort(gateway, &fresh).await;
        if let Some((coord, guard)) = &coord_lock {
            let counter_delta = if fresh.status == DropStatus::Held {
                CounterDelta::AutoRefund
            } else {
                CounterDelta::None
            };
            self.commit_expiry_with_delta(
                coord,
                guard,
                &fresh,
                DropStatus::Expired,
                counter_delta,
                now_unix,
            )
            .await;
        }
        Ok(())
    }

    async fn reconcile_paid_before_purge(
        &self,
        gateway: &Arc<dyn FiberGateway>,
        coord_lock: Option<&(&Arc<DropStateCoordinator>, OwnedMutexGuard<()>)>,
        fresh: &DropRecord,
        now_unix: i64,
    ) {
        let Some((coord, guard)) = coord_lock else {
            tracing::warn!(
                drop_id = %fresh.drop_id,
                "ttl_sweeper observed Paid invoice on expiring drop without state coordinator; skipping invoice cancel"
            );
            return;
        };

        let Ok(fee_base_delta) = fresh.fee_base.parse::<u64>() else {
            tracing::warn!(
                drop_id = %fresh.drop_id,
                "ttl_sweeper found corrupt fee_base on Paid expiring drop"
            );
            return;
        };

        let mut recovered_hex: Option<Zeroizing<String>> = None;
        if let Some(vault) = &self.vault
            && let Some(k) = vault.get(&fresh.drop_id).await
            && sha256_hex(&*k) == fresh.payment_hash
        {
            recovered_hex = Some(Zeroizing::new(hex::encode(*k)));
        }

        if recovered_hex.is_none()
            && let Ok(Ok(payment)) = tokio::time::timeout(
                TTL_GATEWAY_TIMEOUT,
                gateway.buyer_get_payment(&fresh.payment_hash),
            )
            .await
            && let Some(raw_hex) = payment.payment_preimage_hex.as_deref()
        {
            let trimmed = raw_hex
                .trim()
                .strip_prefix("0x")
                .or_else(|| raw_hex.trim().strip_prefix("0X"))
                .unwrap_or_else(|| raw_hex.trim());
            if let Ok(normalized) = normalize_preimage_hex(trimmed)
                && let Ok(decoded) = hex::decode(&normalized)
                && sha256_hex(&decoded) == fresh.payment_hash
            {
                recovered_hex = Some(Zeroizing::new(normalized));
            }
        }

        let Some(preimage_hex) = recovered_hex else {
            tracing::warn!(
                drop_id = %fresh.drop_id,
                "ttl_sweeper observed Paid invoice on expiring drop with unavailable or mismatched preimage; skipping cancel"
            );
            return;
        };

        if let Err(err) = coord
            .commit_transition_locked(
                guard,
                StateTransitionRequest {
                    drop_id: fresh.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending, DropStatus::Held],
                    new_status: DropStatus::Settled,
                    settled_preimage_hex: Some((*preimage_hex).clone()),
                    counter_delta: CounterDelta::Settled { fee_base_delta },
                    updated_at: now_unix,
                },
            )
            .await
        {
            let scrubbed = redact_sensitive_text(&err.to_string());
            tracing::warn!(
                drop_id = %fresh.drop_id,
                error = %scrubbed,
                "ttl_sweeper failed to commit Settled before purge"
            );
        }
    }

    async fn cancel_invoice_best_effort(&self, gateway: &Arc<dyn FiberGateway>, fresh: &DropRecord) {
        match tokio::time::timeout(
            TTL_GATEWAY_TIMEOUT,
            gateway.seller_cancel_invoice(&fresh.payment_hash),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let scrubbed = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    drop_id = %fresh.drop_id,
                    error = %scrubbed,
                    "ttl_sweeper best-effort cancel_invoice failed before purge"
                );
            }
            Err(_) => {
                tracing::warn!(
                    drop_id = %fresh.drop_id,
                    "ttl_sweeper best-effort cancel_invoice timed out before purge"
                );
            }
        }
    }

    async fn commit_expiry_with_delta(
        &self,
        coord: &Arc<DropStateCoordinator>,
        guard: &OwnedMutexGuard<()>,
        fresh: &DropRecord,
        new_status: DropStatus,
        counter_delta: CounterDelta,
        now_unix: i64,
    ) {
        if let Err(err) = coord
            .commit_transition_locked(
                guard,
                StateTransitionRequest {
                    drop_id: fresh.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending, DropStatus::Held],
                    new_status,
                    settled_preimage_hex: None,
                    counter_delta,
                    updated_at: now_unix,
                },
            )
            .await
        {
            let scrubbed = redact_sensitive_text(&err.to_string());
            tracing::warn!(
                drop_id = %fresh.drop_id,
                error = %scrubbed,
                "ttl_sweeper failed to commit pre-purge lifecycle transition"
            );
        }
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
