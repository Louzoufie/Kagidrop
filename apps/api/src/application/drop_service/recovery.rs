//! Pre-bind startup orphan recovery reconciling active `Pending`/`Held` drops lacking RAM `K`
//! against `Seller fnn` `get_invoice` (`FR-5`, `AD-6`, `AD-8`).

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use crate::application::state_coordinator::{
    BuyerPreimageProbe, DropStateCoordinator, StateTransitionRequest, current_unix_secs,
    is_transient_fiber_transport_error, parse_fee_base, probe_preimage_from_buyer_payment,
};
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropStatus, FiberInvoiceStatus, InvoiceState};
use crate::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};

use super::DropService;

const RECOVERY_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const PROD_UNREACHABLE_FAST_FAIL_TIMEOUT: Duration = Duration::from_millis(500);
const NON_PROD_PROBE_TOTAL_BUDGET: Duration = Duration::from_millis(500);
const NON_PROD_PROBE_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(200);
const NON_PROD_PROBE_BACKOFF_MS: [u64; 2] = [100, 200];
const PROD_PROBE_TOTAL_BUDGET: Duration = Duration::from_secs(15);
const PROD_PROBE_BACKOFF_MS: [u64; 5] = [250, 500, 1_000, 2_000, 4_000];

/// Summary emitted by [`run_startup_recovery`] prior to HTTP bind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StartupRecoveryReport {
    pub active_checked: usize,
    pub settled_recovered: usize,
    pub expired_orphans: usize,
    pub cancelled_reconciled: usize,
    pub cancel_attempted: usize,
    pub cancel_errors: usize,
    pub deferred_to_watcher: usize,
    pub row_errors: usize,
}

enum InvoiceProbeResult {
    State(InvoiceState),
    TransportOrTimeoutError,
    RpcBusinessError,
}

struct ReadinessSchedule {
    total_budget: Duration,
    attempt_timeout: Duration,
    backoff_ms: &'static [u64],
}

fn readiness_schedule(config: &AppConfig) -> ReadinessSchedule {
    if config.kagidrop_env == "production" {
        ReadinessSchedule {
            total_budget: PROD_PROBE_TOTAL_BUDGET,
            attempt_timeout: RECOVERY_RPC_TIMEOUT,
            backoff_ms: &PROD_PROBE_BACKOFF_MS,
        }
    } else {
        ReadinessSchedule {
            total_budget: NON_PROD_PROBE_TOTAL_BUDGET,
            attempt_timeout: NON_PROD_PROBE_ATTEMPT_TIMEOUT,
            backoff_ms: &NON_PROD_PROBE_BACKOFF_MS,
        }
    }
}

fn fast_fail_timeout_for_env(config: &AppConfig) -> Duration {
    if config.kagidrop_env == "production" {
        PROD_UNREACHABLE_FAST_FAIL_TIMEOUT
    } else {
        NON_PROD_PROBE_ATTEMPT_TIMEOUT
    }
}

async fn run_readiness_loop<T, F, Fut>(
    schedule: &ReadinessSchedule,
    mut attempt: F,
    mut is_transient: impl FnMut(&T) -> bool,
) -> (T, bool)
where
    F: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let probe_start = Instant::now();
    let mut result = attempt(schedule.attempt_timeout).await;
    let mut attempt_idx = 0usize;

    while is_transient(&result) && attempt_idx < schedule.backoff_ms.len() {
        let elapsed = probe_start.elapsed();
        if elapsed >= schedule.total_budget {
            break;
        }
        let remaining = schedule.total_budget.saturating_sub(elapsed);
        let delay = Duration::from_millis(schedule.backoff_ms[attempt_idx]).min(remaining);
        if delay.is_zero() {
            break;
        }
        tokio::time::sleep(delay).await;
        attempt_idx += 1;

        let remaining_after_sleep = schedule.total_budget.saturating_sub(probe_start.elapsed());
        if remaining_after_sleep.is_zero() {
            break;
        }
        let next_timeout = schedule.attempt_timeout.min(remaining_after_sleep);
        result = attempt(next_timeout).await;
    }

    let unreachable = is_transient(&result);
    (result, unreachable)
}

async fn query_invoice_once(
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    is_demo: bool,
    timeout: Duration,
) -> InvoiceProbeResult {
    match tokio::time::timeout(timeout, fiber_gateway.seller_get_invoice(payment_hash)).await {
        Ok(Ok(state)) => InvoiceProbeResult::State(state),
        Ok(Err(err)) => {
            let safe_err = redact_sensitive_text(&err.to_string());
            tracing::warn!(
                drop_id = %drop_id,
                is_demo,
                error = %safe_err,
                "startup recovery seller_get_invoice failed"
            );
            if is_transient_fiber_transport_error(&err) {
                InvoiceProbeResult::TransportOrTimeoutError
            } else {
                InvoiceProbeResult::RpcBusinessError
            }
        }
        Err(_) => {
            tracing::warn!(
                drop_id = %drop_id,
                is_demo,
                "startup recovery seller_get_invoice timed out"
            );
            InvoiceProbeResult::TransportOrTimeoutError
        }
    }
}

async fn query_first_invoice_with_readiness_probe(
    config: &AppConfig,
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    is_demo: bool,
) -> (InvoiceProbeResult, bool) {
    let schedule = readiness_schedule(config);
    run_readiness_loop(
        &schedule,
        |timeout| query_invoice_once(fiber_gateway, drop_id, payment_hash, is_demo, timeout),
        |res| matches!(res, InvoiceProbeResult::TransportOrTimeoutError),
    )
    .await
}

async fn probe_buyer_payment_with_readiness(
    config: &AppConfig,
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    probed_buyer_readiness: &mut bool,
    buyer_transport_unreachable: &mut bool,
) -> BuyerPreimageProbe {
    if !*probed_buyer_readiness {
        *probed_buyer_readiness = true;
        let schedule = readiness_schedule(config);
        let (res, unreachable) = run_readiness_loop(
            &schedule,
            |timeout| {
                probe_preimage_from_buyer_payment(fiber_gateway, drop_id, payment_hash, timeout)
            },
            |probe| matches!(probe, BuyerPreimageProbe::TransportOrTimeout(_)),
        )
        .await;
        *buyer_transport_unreachable = unreachable;
        res
    } else {
        let timeout = if *buyer_transport_unreachable {
            fast_fail_timeout_for_env(config)
        } else {
            RECOVERY_RPC_TIMEOUT
        };
        probe_preimage_from_buyer_payment(fiber_gateway, drop_id, payment_hash, timeout).await
    }
}

/// Reconciles all `Pending` and `Held` rows (`is_demo = 0` and `is_demo = 1`) lacking RAM `K`
/// against `Seller fnn` `get_invoice` prior to spawning workers or binding HTTP traffic (`AD-6`, `AD-8`).
pub async fn run_startup_recovery(
    config: &AppConfig,
    drop_repo: &Arc<dyn DropRepository>,
    fiber_gateway: &Arc<dyn FiberGateway>,
    preimage_vault: &Arc<dyn PreimageVault>,
    state_coordinator: &Arc<DropStateCoordinator>,
    now_unix: i64,
) -> Result<StartupRecoveryReport, DomainError> {
    let active_drops = drop_repo.list_active_drops().await?;
    if active_drops.is_empty() {
        return Ok(StartupRecoveryReport::default());
    }

    let mut report = StartupRecoveryReport::default();
    let mut probed_readiness = false;
    let mut seller_transport_unreachable = false;
    let mut probed_buyer_readiness = false;
    let mut buyer_transport_unreachable = false;

    for active in active_drops {
        if preimage_vault.get(&active.drop_id).await.is_some() {
            continue;
        }

        let lifecycle_lock = state_coordinator
            .acquire_lifecycle_lock(&active.drop_id)
            .await;

        let fresh = match drop_repo.get_drop(&active.drop_id).await {
            Ok(Some(rec)) => rec,
            Ok(None) => continue,
            Err(err) => {
                report.row_errors += 1;
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::error!(
                    drop_id = %active.drop_id,
                    error = %safe_err,
                    "startup recovery failed loading drop record; skipping row"
                );
                continue;
            }
        };

        if !matches!(fresh.status, DropStatus::Pending | DropStatus::Held) {
            continue;
        }

        if preimage_vault.get(&fresh.drop_id).await.is_some() {
            continue;
        }

        report.active_checked += 1;

        let invoice_probe = if !probed_readiness {
            probed_readiness = true;
            let (probe_res, unreachable) = query_first_invoice_with_readiness_probe(
                config,
                fiber_gateway,
                &fresh.drop_id,
                &fresh.payment_hash,
                fresh.is_demo,
            )
            .await;
            seller_transport_unreachable = unreachable;
            probe_res
        } else if seller_transport_unreachable {
            query_invoice_once(
                fiber_gateway,
                &fresh.drop_id,
                &fresh.payment_hash,
                fresh.is_demo,
                fast_fail_timeout_for_env(config),
            )
            .await
        } else {
            query_invoice_once(
                fiber_gateway,
                &fresh.drop_id,
                &fresh.payment_hash,
                fresh.is_demo,
                RECOVERY_RPC_TIMEOUT,
            )
            .await
        };

        let invoice_status = match invoice_probe {
            InvoiceProbeResult::State(state) => Some(state.status),
            InvoiceProbeResult::TransportOrTimeoutError => {
                if config.kagidrop_env == "production" {
                    report.deferred_to_watcher += 1;
                    tracing::error!(
                        drop_id = %fresh.drop_id,
                        is_demo = fresh.is_demo,
                        "startup recovery could not reach fnn-seller in production; preserving active row for SettlementWatcher"
                    );
                    continue;
                }
                None
            }
            InvoiceProbeResult::RpcBusinessError => None,
        };

        match invoice_status {
            Some(FiberInvoiceStatus::Paid) => {
                match probe_buyer_payment_with_readiness(
                    config,
                    fiber_gateway,
                    &fresh.drop_id,
                    &fresh.payment_hash,
                    &mut probed_buyer_readiness,
                    &mut buyer_transport_unreachable,
                )
                .await
                {
                    BuyerPreimageProbe::Recovered(preimage_hex) => {
                        let fee_base_delta = match parse_fee_base(&fresh.drop_id, &fresh.fee_base) {
                            Ok(val) => val,
                            Err(err) => {
                                report.row_errors += 1;
                                let safe_err = redact_sensitive_text(&err.to_string());
                                tracing::error!(
                                    drop_id = %fresh.drop_id,
                                    is_demo = fresh.is_demo,
                                    error = %safe_err,
                                    "startup recovery encountered corrupt fee_base on Paid row; skipping"
                                );
                                continue;
                            }
                        };
                        match state_coordinator
                            .commit_transition_locked(
                                &lifecycle_lock,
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
                            Ok(true) => report.settled_recovered += 1,
                            Ok(false) => {}
                            Err(err) => {
                                report.row_errors += 1;
                                let safe_err = redact_sensitive_text(&err.to_string());
                                tracing::error!(
                                    drop_id = %fresh.drop_id,
                                    is_demo = fresh.is_demo,
                                    error = %safe_err,
                                    "startup recovery failed committing Paid -> Settled; skipping row"
                                );
                            }
                        }
                    }
                    BuyerPreimageProbe::TransportOrTimeout(msg) => {
                        report.deferred_to_watcher += 1;
                        let safe_err = redact_sensitive_text(&msg);
                        tracing::error!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %safe_err,
                            "startup recovery found Paid invoice while fnn-buyer is transiently unreachable; preserving active row for SettlementWatcher recovery"
                        );
                    }
                    BuyerPreimageProbe::Unrecoverable(msg) => {
                        let safe_err = redact_sensitive_text(&msg);
                        tracing::error!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %safe_err,
                            "startup recovery found Paid invoice with unrecoverable preimage; expiring drop without calling cancel_invoice"
                        );
                        match state_coordinator
                            .commit_transition_locked(
                                &lifecycle_lock,
                                StateTransitionRequest {
                                    drop_id: fresh.drop_id.clone(),
                                    expected_from: vec![DropStatus::Pending, DropStatus::Held],
                                    new_status: DropStatus::Expired,
                                    settled_preimage_hex: None,
                                    counter_delta: CounterDelta::None,
                                    updated_at: now_unix,
                                },
                            )
                            .await
                        {
                            Ok(true) => report.expired_orphans += 1,
                            Ok(false) => {}
                            Err(err) => {
                                report.row_errors += 1;
                                let safe_err = redact_sensitive_text(&err.to_string());
                                tracing::error!(
                                    drop_id = %fresh.drop_id,
                                    is_demo = fresh.is_demo,
                                    error = %safe_err,
                                    "startup recovery failed expiring unrecoverable Paid row; skipping"
                                );
                            }
                        }
                    }
                }
            }
            Some(FiberInvoiceStatus::Cancelled) => {
                let counter_delta = if fresh.status == DropStatus::Held {
                    CounterDelta::AutoRefund
                } else {
                    CounterDelta::None
                };
                match state_coordinator
                    .commit_transition_locked(
                        &lifecycle_lock,
                        StateTransitionRequest {
                            drop_id: fresh.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending, DropStatus::Held],
                            new_status: DropStatus::Cancelled,
                            settled_preimage_hex: None,
                            counter_delta,
                            updated_at: now_unix,
                        },
                    )
                    .await
                {
                    Ok(true) => report.cancelled_reconciled += 1,
                    Ok(false) => {}
                    Err(err) => {
                        report.row_errors += 1;
                        let safe_err = redact_sensitive_text(&err.to_string());
                        tracing::error!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %safe_err,
                            "startup recovery failed reconciling Cancelled row; skipping"
                        );
                    }
                }
            }
            Some(
                FiberInvoiceStatus::Open
                | FiberInvoiceStatus::Received
                | FiberInvoiceStatus::Expired,
            )
            | None => {
                report.cancel_attempted += 1;
                let cancel_timeout = if seller_transport_unreachable {
                    fast_fail_timeout_for_env(config)
                } else {
                    RECOVERY_RPC_TIMEOUT
                };
                let mut cancel_transient_failed = false;
                match tokio::time::timeout(
                    cancel_timeout,
                    fiber_gateway.seller_cancel_invoice(&fresh.payment_hash),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        report.cancel_errors += 1;
                        if is_transient_fiber_transport_error(&err) {
                            cancel_transient_failed = true;
                        }
                        let safe_err = redact_sensitive_text(&err.to_string());
                        tracing::warn!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %safe_err,
                            "startup recovery best-effort cancel_invoice failed"
                        );
                    }
                    Err(_) => {
                        report.cancel_errors += 1;
                        cancel_transient_failed = true;
                        tracing::warn!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            "startup recovery best-effort cancel_invoice timed out"
                        );
                    }
                }

                let has_locked_tlc = fresh.status == DropStatus::Held
                    || invoice_status == Some(FiberInvoiceStatus::Received);
                if cancel_transient_failed
                    && config.kagidrop_env == "production"
                    && has_locked_tlc
                {
                    report.deferred_to_watcher += 1;
                    tracing::error!(
                        drop_id = %fresh.drop_id,
                        is_demo = fresh.is_demo,
                        "startup recovery could not cancel Held/Received invoice in production; preserving active row for SettlementWatcher"
                    );
                    continue;
                }

                let counter_delta = if has_locked_tlc {
                    CounterDelta::AutoRefund
                } else {
                    CounterDelta::None
                };

                match state_coordinator
                    .commit_transition_locked(
                        &lifecycle_lock,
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
                    Ok(true) => report.expired_orphans += 1,
                    Ok(false) => {}
                    Err(err) => {
                        report.row_errors += 1;
                        let safe_err = redact_sensitive_text(&err.to_string());
                        tracing::error!(
                            drop_id = %fresh.drop_id,
                            is_demo = fresh.is_demo,
                            error = %safe_err,
                            "startup recovery failed expiring orphaned row; skipping"
                        );
                    }
                }
            }
        }
    }

    Ok(report)
}

impl DropService {
    /// Runs [`run_startup_recovery`] at the current system Unix timestamp.
    pub async fn recover_orphaned_drops(&self) -> Result<StartupRecoveryReport, DomainError> {
        self.recover_orphaned_drops_at(current_unix_secs()).await
    }

    /// Runs [`run_startup_recovery`] at `now_unix` using this service's wired repositories and gateways.
    pub async fn recover_orphaned_drops_at(
        &self,
        now_unix: i64,
    ) -> Result<StartupRecoveryReport, DomainError> {
        run_startup_recovery(
            &self.config,
            &self.drop_repo,
            &self.fiber_gateway,
            &self.preimage_vault,
            &self.state_coordinator,
            now_unix,
        )
        .await
    }
}
