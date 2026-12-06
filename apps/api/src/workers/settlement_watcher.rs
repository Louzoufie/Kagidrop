//! Independent 500ms `Received` Hold Invoice settlement & TLC expiry safety watcher (`AD-6`, `AD-7`, `AD-8`, `AD-9`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use crate::application::state_coordinator::{
    DropStateCoordinator, StateTransitionRequest, current_unix_secs, is_ttl_expired,
    normalize_preimage_hex,
};
use crate::domain::crypto::sha256_hex;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropRecord, DropStatus, FiberInvoiceStatus};
use crate::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};

pub const DEFAULT_SETTLEMENT_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const SETTLE_SLA_DURATION: Duration = Duration::from_secs(3);
const MAX_CONCURRENT_DROP_CHECKS: usize = 16;
const MAX_CONCURRENT_BACKGROUND_TICKS: usize = 4;

/// RAII guard releasing `drop_id` from `in_flight` on early return or panic.
struct InFlightGuard {
    drop_id: DropId,
    in_flight: Arc<Mutex<HashSet<DropId>>>,
}

impl InFlightGuard {
    fn try_acquire(drop_id: DropId, in_flight: Arc<Mutex<HashSet<DropId>>>) -> Option<Self> {
        let mut guard = in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.insert(drop_id.clone()) {
            return None;
        }
        drop(guard);
        Some(Self {
            drop_id,
            in_flight,
        })
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.drop_id);
    }
}

/// Independent 500ms polling worker reconciling `Pending` and `Held` Hold Invoices against
/// `Seller fnn` `get_invoice` without ever taking `rebalance_lock` (`AD-8`, `P1-020`).
#[derive(Clone)]
pub struct SettlementWatcher {
    config: Arc<AppConfig>,
    drop_repo: Arc<dyn DropRepository>,
    fiber_gateway: Arc<dyn FiberGateway>,
    preimage_vault: Arc<dyn PreimageVault>,
    state_coordinator: Arc<DropStateCoordinator>,
    poll_interval: Duration,
    in_flight: Arc<Mutex<HashSet<DropId>>>,
    unrecoverable_ttl_paid: Arc<Mutex<HashSet<DropId>>>,
}

impl SettlementWatcher {
    /// Creates a new [`SettlementWatcher`] with the canonical `500ms` poll cadence.
    #[must_use]
    pub fn new(
        config: Arc<AppConfig>,
        drop_repo: Arc<dyn DropRepository>,
        fiber_gateway: Arc<dyn FiberGateway>,
        preimage_vault: Arc<dyn PreimageVault>,
        state_coordinator: Arc<DropStateCoordinator>,
    ) -> Self {
        Self {
            config,
            drop_repo,
            fiber_gateway,
            preimage_vault,
            state_coordinator,
            poll_interval: DEFAULT_SETTLEMENT_POLL_INTERVAL,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            unrecoverable_ttl_paid: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Overrides the polling cadence (clamped to `>= 1ms`, primarily for deterministic tests).
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(Duration::from_millis(1));
        self
    }

    /// Returns the configured polling interval.
    #[must_use]
    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    /// Runs a single reconciliation pass over all active (`Pending` / `Held`) drops at `now_unix`.
    pub async fn tick_once(&self, now_unix: i64) -> Result<(), DomainError> {
        let active_drops = self.drop_repo.list_active_drops().await?;
        if active_drops.is_empty() {
            return Ok(());
        }

        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DROP_CHECKS));
        let mut join_set = JoinSet::new();

        for drop_record in active_drops {
            let permit = semaphore
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| DomainError::Internal(format!("watcher semaphore closed: {err}")))?;
            let watcher = self.clone();
            let drop_id = drop_record.drop_id;
            let drop_id_log = drop_id.clone();
            join_set.spawn(async move {
                let _permit = permit;
                let res = watcher.reconcile_drop(drop_id, now_unix).await;
                if let Err(ref err) = res {
                    let scrubbed = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        drop_id = %drop_id_log,
                        error = %scrubbed,
                        "settlement_watcher drop reconciliation returned error"
                    );
                }
                res
            });
        }

        let mut first_err: Option<DomainError> = None;
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(DomainError::Internal(format!(
                            "settlement_watcher drop task panicked: {join_err}"
                        )));
                    }
                }
            }
        }

        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Spawns the background `500ms` reconciliation loop until `shutdown` signals `true` or closes.
    pub fn spawn(self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(self.poll_interval);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let tick_limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_BACKGROUND_TICKS));
            let mut active_ticks = JoinSet::new();

            loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    Some(res) = active_ticks.join_next(), if !active_ticks.is_empty() => {
                        if let Err(err) = res {
                            tracing::error!(error = %err, "settlement_watcher tick task panicked");
                        }
                    }
                    _ = interval.tick() => {
                        if *shutdown.borrow() {
                            break;
                        }
                        if let Ok(permit) = tick_limiter.clone().try_acquire_owned() {
                            let watcher = self.clone();
                            active_ticks.spawn(async move {
                                let _permit = permit;
                                if let Err(err) = watcher.tick_once(current_unix_secs()).await {
                                    let scrubbed = redact_sensitive_text(&err.to_string());
                                    tracing::error!(error = %scrubbed, "settlement_watcher tick failed");
                                }
                            });
                        }
                    }
                }
            }

            while let Some(res) = active_ticks.join_next().await {
                if let Err(err) = res {
                    tracing::error!(error = %err, "settlement_watcher tick task failed during shutdown drain");
                }
            }
        })
    }

    async fn cancel_invoice_with_sla(
        &self,
        drop_id: &DropId,
        payment_hash: &str,
        is_demo: bool,
        context: &str,
    ) -> Result<(), ()> {
        match tokio::time::timeout(
            SETTLE_SLA_DURATION,
            self.fiber_gateway.seller_cancel_invoice(payment_hash),
        )
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                let scrubbed = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    drop_id = %drop_id,
                    is_demo,
                    context,
                    error = %scrubbed,
                    "seller_cancel_invoice failed"
                );
                Err(())
            }
            Err(_) => {
                tracing::warn!(
                    drop_id = %drop_id,
                    is_demo,
                    context,
                    "seller_cancel_invoice exceeded 3s SLA timeout"
                );
                Err(())
            }
        }
    }

    async fn reconcile_drop(&self, drop_id: DropId, now_unix: i64) -> Result<(), DomainError> {
        let Some(_inflight_guard) =
            InFlightGuard::try_acquire(drop_id.clone(), Arc::clone(&self.in_flight))
        else {
            return Ok(());
        };

        let Some(initial) = self.drop_repo.get_drop(&drop_id).await? else {
            return Ok(());
        };

        if !matches!(initial.status, DropStatus::Pending | DropStatus::Held) {
            return Ok(());
        }

        // Poll Seller fnn get_invoice BEFORE acquiring lifecycle_lock so routine Open polls never
        // cause spurious 409 ALREADY_INFLIGHT rejections on concurrent POST /api/drops/{id}/demo-pay.
        let invoice_state = match tokio::time::timeout(
            SETTLE_SLA_DURATION,
            self.fiber_gateway.seller_get_invoice(&initial.payment_hash),
        )
        .await
        {
            Ok(Ok(state)) => state,
            Ok(Err(err)) => {
                let scrubbed = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    drop_id = %initial.drop_id,
                    is_demo = initial.is_demo,
                    status = ?initial.status,
                    error = %scrubbed,
                    "settlement_watcher failed to query seller get_invoice; skipping drop"
                );
                return Ok(());
            }
            Err(_) => {
                tracing::warn!(
                    drop_id = %initial.drop_id,
                    is_demo = initial.is_demo,
                    status = ?initial.status,
                    "settlement_watcher seller get_invoice exceeded 3s SLA timeout; skipping drop"
                );
                return Ok(());
            }
        };

        let initial_ttl_expired =
            is_ttl_expired(initial.created_at, self.config.blob_ttl_secs, now_unix);
        if invoice_state.status == FiberInvoiceStatus::Open
            && now_unix < initial.expiry_unix
            && !initial_ttl_expired
        {
            return Ok(());
        }

        let Ok(lifecycle_lock) = self.state_coordinator.try_acquire_lifecycle_lock(&drop_id).await
        else {
            return Ok(());
        };

        let Some(fresh) = self.drop_repo.get_drop(&drop_id).await? else {
            return Ok(());
        };

        if !matches!(fresh.status, DropStatus::Pending | DropStatus::Held) {
            return Ok(());
        }

        if is_ttl_expired(fresh.created_at, self.config.blob_ttl_secs, now_unix)
            && invoice_state.status != FiberInvoiceStatus::Paid
        {
            if invoice_state.status == FiberInvoiceStatus::Received {
                return self
                    .cancel_ttl_expired_received(&lifecycle_lock, &fresh, now_unix)
                    .await;
            }
            return self
                .reconcile_expired_or_cancelled(
                    &lifecycle_lock,
                    &fresh,
                    invoice_state.status,
                    now_unix,
                )
                .await;
        }

        match invoice_state.status {
            FiberInvoiceStatus::Paid => {
                self.reconcile_paid(&lifecycle_lock, &fresh, now_unix).await
            }
            FiberInvoiceStatus::Expired | FiberInvoiceStatus::Cancelled => {
                self.reconcile_expired_or_cancelled(
                    &lifecycle_lock,
                    &fresh,
                    invoice_state.status,
                    now_unix,
                )
                .await
            }
            FiberInvoiceStatus::Open if now_unix >= fresh.expiry_unix => {
                self.reconcile_expired_or_cancelled(
                    &lifecycle_lock,
                    &fresh,
                    FiberInvoiceStatus::Open,
                    now_unix,
                )
                .await
            }
            FiberInvoiceStatus::Open => Ok(()),
            FiberInvoiceStatus::Received => {
                self.reconcile_received(
                    &lifecycle_lock,
                    &fresh,
                    invoice_state.tlc_expiry_unix,
                    now_unix,
                )
                .await
            }
        }
    }

    async fn reconcile_paid(
        &self,
        lifecycle_lock: &tokio::sync::OwnedMutexGuard<()>,
        fresh: &DropRecord,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        let fee_base_delta = parse_fee_base(fresh)?;
        let preimage_hex = match self.recover_settled_preimage_hex(fresh).await {
            Ok(hex_val) => {
                let mut seen = self
                    .unrecoverable_ttl_paid
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                seen.remove(&fresh.drop_id);
                hex_val
            }
            Err(err) => {
                if is_ttl_expired(fresh.created_at, self.config.blob_ttl_secs, now_unix) {
                    let first_log = {
                        let mut seen = self
                            .unrecoverable_ttl_paid
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if seen.len() >= 128 {
                            seen.clear();
                        }
                        seen.insert(fresh.drop_id.clone())
                    };
                    if first_log {
                        let scrubbed = redact_sensitive_text(&err.to_string());
                        tracing::error!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %scrubbed,
                            "TTL-expired Paid invoice cannot recover preimage; awaiting TtlSweeper purge"
                        );
                    }
                    return Ok(());
                }
                return Err(err);
            }
        };

        self.state_coordinator
            .commit_transition_locked(
                lifecycle_lock,
                StateTransitionRequest {
                    drop_id: fresh.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending, DropStatus::Held],
                    new_status: DropStatus::Settled,
                    settled_preimage_hex: Some((*preimage_hex).clone()),
                    counter_delta: CounterDelta::Settled { fee_base_delta },
                    updated_at: now_unix,
                },
            )
            .await?;
        Ok(())
    }

    async fn recover_settled_preimage_hex(
        &self,
        fresh: &DropRecord,
    ) -> Result<Zeroizing<String>, DomainError> {
        if let Some(k) = self.preimage_vault.get(&fresh.drop_id).await {
            if sha256_hex(&*k) != fresh.payment_hash {
                tracing::error!(
                    drop_id = %fresh.drop_id,
                    "PreimageVault entry SHA-256 digest does not match drop payment_hash"
                );
                return Err(DomainError::Internal(format!(
                    "PreimageVault digest mismatch for {}",
                    fresh.drop_id
                )));
            }
            return Ok(Zeroizing::new(hex::encode(*k)));
        }

        let payment = tokio::time::timeout(
            SETTLE_SLA_DURATION,
            self.fiber_gateway.buyer_get_payment(&fresh.payment_hash),
        )
        .await
        .map_err(|_| {
            DomainError::Internal(format!(
                "Paid invoice recovery timed out querying buyer get_payment for {}",
                fresh.drop_id
            ))
        })?
        .map_err(|err| {
            DomainError::Internal(format!(
                "Paid invoice recovery failed to query buyer get_payment for {}: {}",
                fresh.drop_id,
                redact_sensitive_text(&err.to_string())
            ))
        })?;

        let raw_hex = payment.payment_preimage_hex.as_deref().ok_or_else(|| {
            DomainError::Internal(format!(
                "Paid invoice recovery missing preimage in both PreimageVault and buyer get_payment for {}",
                fresh.drop_id
            ))
        })?;
        let trimmed = raw_hex
            .trim()
            .strip_prefix("0x")
            .or_else(|| raw_hex.trim().strip_prefix("0X"))
            .unwrap_or_else(|| raw_hex.trim());
        let normalized = normalize_preimage_hex(trimmed)?;
        let decoded = hex::decode(&normalized).map_err(|err| {
            DomainError::Internal(format!(
                "Paid invoice recovery received non-hex preimage for {}: {err}",
                fresh.drop_id
            ))
        })?;
        if sha256_hex(&decoded) != fresh.payment_hash {
            tracing::error!(
                drop_id = %fresh.drop_id,
                "Recovered buyer get_payment preimage SHA-256 digest does not match payment_hash"
            );
            return Err(DomainError::Internal(format!(
                "Paid invoice recovery preimage SHA-256 mismatch for {}",
                fresh.drop_id
            )));
        }
        Ok(Zeroizing::new(normalized))
    }

    async fn cancel_ttl_expired_received(
        &self,
        lifecycle_lock: &tokio::sync::OwnedMutexGuard<()>,
        fresh: &DropRecord,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        if self
            .cancel_invoice_with_sla(
                &fresh.drop_id,
                &fresh.payment_hash,
                fresh.is_demo,
                "ttl_expired_received",
            )
            .await
            .is_ok()
        {
            self.state_coordinator
                .commit_transition_locked(
                    lifecycle_lock,
                    StateTransitionRequest {
                        drop_id: fresh.drop_id.clone(),
                        expected_from: vec![DropStatus::Pending, DropStatus::Held],
                        new_status: DropStatus::Expired,
                        settled_preimage_hex: None,
                        counter_delta: CounterDelta::AutoRefund,
                        updated_at: now_unix,
                    },
                )
                .await?;
        }
        Ok(())
    }

    async fn reconcile_expired_or_cancelled(
        &self,
        lifecycle_lock: &tokio::sync::OwnedMutexGuard<()>,
        fresh: &DropRecord,
        invoice_status: FiberInvoiceStatus,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        if invoice_status == FiberInvoiceStatus::Open {
            if self
                .cancel_invoice_with_sla(
                    &fresh.drop_id,
                    &fresh.payment_hash,
                    fresh.is_demo,
                    "open_past_expiry",
                )
                .await
                .is_err()
            {
                return Ok(());
            }
        } else if invoice_status == FiberInvoiceStatus::Expired {
            let _ = self
                .cancel_invoice_with_sla(
                    &fresh.drop_id,
                    &fresh.payment_hash,
                    fresh.is_demo,
                    "best_effort_expired",
                )
                .await;
        }

        let target_status = if invoice_status == FiberInvoiceStatus::Cancelled {
            DropStatus::Cancelled
        } else {
            DropStatus::Expired
        };

        let counter_delta = if fresh.status == DropStatus::Held {
            CounterDelta::AutoRefund
        } else {
            CounterDelta::None
        };

        self.state_coordinator
            .commit_transition_locked(
                lifecycle_lock,
                StateTransitionRequest {
                    drop_id: fresh.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending, DropStatus::Held],
                    new_status: target_status,
                    settled_preimage_hex: None,
                    counter_delta,
                    updated_at: now_unix,
                },
            )
            .await?;
        Ok(())
    }

    async fn reconcile_received(
        &self,
        lifecycle_lock: &tokio::sync::OwnedMutexGuard<()>,
        fresh: &DropRecord,
        tlc_expiry_unix: Option<i64>,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        if fresh.status == DropStatus::Pending {
            self.state_coordinator
                .commit_transition_locked(
                    lifecycle_lock,
                    StateTransitionRequest {
                        drop_id: fresh.drop_id.clone(),
                        expected_from: vec![DropStatus::Pending],
                        new_status: DropStatus::Held,
                        settled_preimage_hex: None,
                        counter_delta: CounterDelta::None,
                        updated_at: now_unix,
                    },
                )
                .await?;
        }

        if self.preimage_vault.is_withhold_settle(&fresh.drop_id).await {
            tracing::debug!(
                drop_id = %fresh.drop_id,
                is_demo = fresh.is_demo,
                "settlement_watcher skipping settle/cancel due to volatile withhold_settle"
            );
            return Ok(());
        }

        let effective_cutoff_unix =
            tlc_expiry_unix.map_or(fresh.expiry_unix, |tlc| fresh.expiry_unix.min(tlc));
        let margin_secs = i64::try_from(self.config.settle_safety_margin_secs).unwrap_or(i64::MAX);
        let safe_to_settle = now_unix.saturating_add(margin_secs) < effective_cutoff_unix;

        if safe_to_settle && let Some(k) = self.preimage_vault.get(&fresh.drop_id).await {
            let fee_base_delta = parse_fee_base(fresh)?;
            let settle_start = Instant::now();
            let settle_outcome = tokio::time::timeout(
                SETTLE_SLA_DURATION,
                self.fiber_gateway
                    .seller_settle_invoice(&fresh.payment_hash, &k),
            )
            .await;
            let elapsed_ms = u64::try_from(settle_start.elapsed().as_millis()).unwrap_or(u64::MAX);

            match settle_outcome {
                Ok(Ok(())) => {
                    let preimage_hex = Zeroizing::new(hex::encode(*k));
                    self.state_coordinator
                        .commit_transition_locked(
                            lifecycle_lock,
                            StateTransitionRequest {
                                drop_id: fresh.drop_id.clone(),
                                expected_from: vec![DropStatus::Pending, DropStatus::Held],
                                new_status: DropStatus::Settled,
                                settled_preimage_hex: Some((*preimage_hex).clone()),
                                counter_delta: CounterDelta::Settled { fee_base_delta },
                                updated_at: now_unix,
                            },
                        )
                        .await?;
                    tracing::info!(
                        drop_id = %fresh.drop_id,
                        is_demo = fresh.is_demo,
                        tlc_expiry_unix = ?tlc_expiry_unix,
                        effective_cutoff_unix,
                        elapsed_ms,
                        "settled Received Hold Invoice within SLA"
                    );
                }
                Ok(Err(err)) => {
                    let scrubbed = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        drop_id = %fresh.drop_id,
                        is_demo = fresh.is_demo,
                        tlc_expiry_unix = ?tlc_expiry_unix,
                        effective_cutoff_unix,
                        elapsed_ms,
                        error = %scrubbed,
                        "seller_settle_invoice failed transiently; leaving drop Held for next tick"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        drop_id = %fresh.drop_id,
                        is_demo = fresh.is_demo,
                        tlc_expiry_unix = ?tlc_expiry_unix,
                        effective_cutoff_unix,
                        elapsed_ms,
                        "seller_settle_invoice exceeded 3s SLA timeout; leaving drop Held for reconciliation"
                    );
                }
            }
            return Ok(());
        }

        tracing::warn!(
            drop_id = %fresh.drop_id,
            is_demo = fresh.is_demo,
            tlc_expiry_unix = ?tlc_expiry_unix,
            effective_cutoff_unix,
            safe_to_settle,
            "settlement_watcher triggering auto-refund cancel_invoice due to cutoff safety margin or missing preimage"
        );

        if self
            .cancel_invoice_with_sla(
                &fresh.drop_id,
                &fresh.payment_hash,
                fresh.is_demo,
                "received_cutoff_or_missing_k",
            )
            .await
            .is_ok()
        {
            let target_status = if now_unix >= fresh.expiry_unix {
                DropStatus::Expired
            } else {
                DropStatus::Cancelled
            };
            self.state_coordinator
                .commit_transition_locked(
                    lifecycle_lock,
                    StateTransitionRequest {
                        drop_id: fresh.drop_id.clone(),
                        expected_from: vec![DropStatus::Pending, DropStatus::Held],
                        new_status: target_status,
                        settled_preimage_hex: None,
                        counter_delta: CounterDelta::AutoRefund,
                        updated_at: now_unix,
                    },
                )
                .await?;
        }

        Ok(())
    }
}

fn parse_fee_base(fresh: &DropRecord) -> Result<u64, DomainError> {
    fresh.fee_base.parse::<u64>().map_err(|err| {
        DomainError::Internal(format!("corrupt fee_base for {}: {err}", fresh.drop_id))
    })
}
