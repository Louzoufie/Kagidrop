//! Isolated Judge timeout simulation (`POST /api/drops/:id/demo-timeout`) with panic/abort/deadline-safe
//! RAII `Drop` guard (`FR-13`, `UJ-4`, `AD-6`, `AD-7`, `AD-8`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard, OwnedRwLockReadGuard, RwLock};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::DEFAULT_MAX_FEE_RATE_PPM;
use crate::application::state_coordinator::{
    DropStateCoordinator, StateTransitionRequest, current_unix_secs, is_payment_not_found_error,
    is_transient_fiber_transport_error, is_ttl_expired, parse_fee_base,
    recover_settled_preimage_with_vault,
};
use crate::domain::error::DomainError;
use crate::domain::models::{
    DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus,
};
use crate::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};

use super::{
    DEMO_PAY_GET_PAYMENT_TIMEOUT, DEMO_PAY_MAX_FEE_OVERHEAD_BASE, DemoInflightKind,
    DemoPayInflightMap, DropService, demo_pay::insert_inflight_entry_in_map,
};

const WATCHER_HELD_GRACE_WINDOW: Duration = Duration::from_millis(650);
const SIMULATION_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CANCEL_SLA_DURATION: Duration = Duration::from_secs(3);
const CANCEL_RETRY_BACKOFF: Duration = Duration::from_millis(150);
const MAX_CANCEL_ATTEMPTS: usize = 3;
const FALLBACK_GET_INVOICE_TIMEOUT: Duration = Duration::from_secs(2);
const REBALANCE_READ_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const DEMO_TIMEOUT_SEND_PAYMENT_TIMEOUT: Duration = Duration::from_secs(12);

/// Response payload metadata returned by [`DropService::demo_timeout`] (`HTTP 202`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoTimeoutOutcome {
    pub status: &'static str,
}

#[derive(Clone)]
struct SimulationContext {
    drop_id: DropId,
    payment_hash: String,
    inflight_key: (DropId, i64),
    inflight_seq: Arc<StdMutex<Option<u64>>>,
    withhold_armed: Arc<AtomicBool>,
    drop_repo: Arc<dyn DropRepository>,
    preimage_vault: Arc<dyn PreimageVault>,
    fiber_gateway: Arc<dyn FiberGateway>,
    state_coordinator: Arc<DropStateCoordinator>,
    demo_pay_inflight: Arc<Mutex<DemoPayInflightMap>>,
    rebalance_lock: Arc<RwLock<()>>,
}

/// Panic-, abort-, and deadline-safe RAII guard ensuring `withhold_settle`, `demo_pay_inflight`,
/// and any locked `Received` Hold Invoice can never remain stranded if simulation terminates early.
struct TimeoutSimulationGuard {
    runtime_handle: tokio::runtime::Handle,
    ctx: SimulationContext,
    rebalance_read: Option<OwnedRwLockReadGuard<()>>,
    payment_dispatched: bool,
    armed: bool,
}

impl TimeoutSimulationGuard {
    fn new(
        runtime_handle: tokio::runtime::Handle,
        ctx: SimulationContext,
        rebalance_read: OwnedRwLockReadGuard<()>,
    ) -> Self {
        Self {
            runtime_handle,
            ctx,
            rebalance_read: Some(rebalance_read),
            payment_dispatched: false,
            armed: true,
        }
    }

    fn mark_payment_dispatched(&mut self) {
        self.payment_dispatched = true;
    }

    fn has_rebalance_read(&self) -> bool {
        self.rebalance_read.is_some()
    }

    fn release_rebalance_read(&mut self) {
        self.rebalance_read = None;
    }

    fn set_rebalance_read(&mut self, guard: OwnedRwLockReadGuard<()>) {
        self.rebalance_read = Some(guard);
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.rebalance_read = None;
    }
}

impl Drop for TimeoutSimulationGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        // Release rebalance_lock.read() BEFORE spawning compensation so compensation can never
        // invert `lifecycle_lock -> rebalance_lock.read()` ordering.
        drop(self.rebalance_read.take());
        let ctx = self.ctx.clone();
        let payment_dispatched = self.payment_dispatched;
        drop(self.runtime_handle.spawn(async move {
            compensate_aborted_simulation(&ctx, payment_dispatched).await;
        }));
    }
}

impl DropService {
    /// Initiates an isolated Judge timeout simulation on an `is_demo == true` `Pending` drop
    /// using the current system Unix timestamp (`FR-13`, `UJ-4`, `AD-6`, `AD-7`, `AD-8`).
    pub async fn demo_timeout(&self, raw_id: &str) -> Result<DemoTimeoutOutcome, DomainError> {
        self.demo_timeout_at(raw_id, current_unix_secs()).await
    }

    /// Initiates an isolated Judge timeout simulation enforcing TTL, `is_demo == true`,
    /// `status == Pending`, lock hierarchy (`lifecycle_lock -> rebalance_lock.read()`), and
    /// RAII `Drop` safety at `now_unix`.
    pub async fn demo_timeout_at(
        &self,
        raw_id: &str,
        now_unix: i64,
    ) -> Result<DemoTimeoutOutcome, DomainError> {
        let drop_id = DropId::parse(raw_id)
            .map_err(|_| DomainError::NotFound("Requested drop was not found".to_string()))?;

        // 1. Pre-lock production isolation (`HTTP 403`) & missing/TTL (`HTTP 404`) check so
        //    non-demo drops are rejected immediately without waiting on or leaking `409`.
        let initial_record = self
            .drop_repo
            .get_drop(&drop_id)
            .await?
            .ok_or_else(|| DomainError::NotFound("Requested drop was not found".to_string()))?;

        if is_ttl_expired(initial_record.created_at, self.config.blob_ttl_secs, now_unix) {
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if !initial_record.is_demo {
            return Err(DomainError::Forbidden(
                "demo-timeout simulation is restricted to is_demo drops".to_string(),
            ));
        }

        // 2. Non-blocking per-drop single-flight lock strictly BEFORE rebalance_lock.read().
        let lifecycle_guard = self
            .state_coordinator
            .try_acquire_lifecycle_lock(&drop_id)
            .await
            .map_err(|_| {
                DomainError::AlreadyInflight(format!(
                    "drop {drop_id} already has a payment or lifecycle transition in flight"
                ))
            })?;

        // 3. TOCTOU re-load inside lifecycle_lock.
        let Some(record) = self.drop_repo.get_drop(&drop_id).await? else {
            self.remove_demo_pay_inflight_for_drop(&drop_id).await;
            return Err(DomainError::NotFound(
                "Requested drop was not found".to_string(),
            ));
        };

        if !record.is_demo {
            return Err(DomainError::Forbidden(
                "demo-timeout simulation is restricted to is_demo drops".to_string(),
            ));
        }

        self.validate_demo_action_window(&record, now_unix, "demo-timeout")
            .await?;

        let inflight_key = (drop_id.clone(), record.expiry_unix);
        self.check_and_prune_demo_inflight(
            &drop_id,
            &record.payment_hash,
            &inflight_key,
            now_unix,
            "demo-timeout",
        )
        .await?;

        let fee_base = parse_fee_base(&record.drop_id, &record.fee_base)?;
        let max_fee_amount = fee_base.saturating_add(DEMO_PAY_MAX_FEE_OVERHEAD_BASE);

        // 4. Acquire rebalance_lock.read() strictly AFTER lifecycle_lock (`AD-6`, `AD-9`),
        //    then re-check TTL/expiry/safety window before mutating volatile RAM state.
        let wait_start = Instant::now();
        let rebalance_read = self.rebalance_lock.clone().read_owned().await;
        let waited_secs = i64::try_from(wait_start.elapsed().as_secs()).unwrap_or(i64::MAX);
        let now_after = now_unix.saturating_add(waited_secs);
        self.validate_demo_action_window(&record, now_after, "demo-timeout")
            .await?;

        let ctx = SimulationContext {
            drop_id: drop_id.clone(),
            payment_hash: record.payment_hash,
            inflight_key,
            inflight_seq: Arc::new(StdMutex::new(None)),
            withhold_armed: Arc::new(AtomicBool::new(false)),
            drop_repo: Arc::clone(&self.drop_repo),
            preimage_vault: Arc::clone(&self.preimage_vault),
            fiber_gateway: Arc::clone(&self.fiber_gateway),
            state_coordinator: Arc::clone(&self.state_coordinator),
            demo_pay_inflight: Arc::clone(&self.demo_pay_inflight),
            rebalance_lock: Arc::clone(&self.rebalance_lock),
        };
        let runtime_handle = tokio::runtime::Handle::current();

        let hold_invoice = record.hold_invoice;
        let hold_duration = self.demo_timeout_hold_duration;
        let overall_deadline = self.demo_timeout_overall_deadline;

        // Move locks into a non-cancellable spawned task BEFORE inserting inflight or setting
        // `withhold_settle = true`, and wrap with `TimeoutSimulationGuard` immediately so HTTP
        // disconnects or panics at any `.await` can never orphan inflight/vault/TLC state.
        let join_res = tokio::spawn(async move {
            let mut guard = TimeoutSimulationGuard::new(runtime_handle, ctx, rebalance_read);

            let seq = insert_inflight_entry_in_map(
                &guard.ctx.demo_pay_inflight,
                guard.ctx.inflight_key.clone(),
                DemoInflightKind::DemoTimeout,
            )
            .await;
            *guard
                .ctx
                .inflight_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(seq);

            guard.ctx.withhold_armed.store(true, Ordering::SeqCst);
            guard
                .ctx
                .preimage_vault
                .set_withhold_settle(&guard.ctx.drop_id, true)
                .await;

            let dispatch_start = Instant::now();
            let send_outcome = tokio::time::timeout(
                DEMO_TIMEOUT_SEND_PAYMENT_TIMEOUT,
                guard.ctx.fiber_gateway.buyer_send_payment(
                    &hold_invoice,
                    max_fee_amount,
                    DEFAULT_MAX_FEE_RATE_PPM,
                ),
            )
            .await;

            let res = match send_outcome {
                Ok(inner) => inner,
                Err(_) => Err(DomainError::UpstreamRpc(format!(
                    "[fnn-buyer] RPC 'send_payment' timed out after {}s for {}",
                    DEMO_TIMEOUT_SEND_PAYMENT_TIMEOUT.as_secs(),
                    guard.ctx.drop_id
                ))),
            };

            match res {
                Ok(payment) if payment.status == FiberPaymentStatus::Failed => {
                    clear_withhold_and_inflight(&guard.ctx).await;
                    guard.disarm();
                    drop(lifecycle_guard);
                    Err(DomainError::UpstreamRpc(format!(
                        "[fnn-buyer] send_payment failed immediately for {}",
                        guard.ctx.drop_id
                    )))
                }
                Ok(_) => {
                    guard.mark_payment_dispatched();
                    // Release lifecycle_lock BEFORE SettlementWatcher needs it for Pending -> Held!
                    drop(lifecycle_guard);
                    let remaining_deadline =
                        overall_deadline.saturating_sub(dispatch_start.elapsed());
                    tokio::spawn(run_bounded_simulation(
                        guard,
                        hold_duration,
                        remaining_deadline,
                    ));
                    Ok(())
                }
                Err(err) => {
                    let check = tokio::time::timeout(
                        DEMO_PAY_GET_PAYMENT_TIMEOUT,
                        guard
                            .ctx
                            .fiber_gateway
                            .buyer_get_payment(&guard.ctx.payment_hash),
                    )
                    .await;
                    let may_have_locked_tlc = match check {
                        Ok(Ok(res)) => res.status != FiberPaymentStatus::Failed,
                        Err(_) => true,
                        Ok(Err(lookup_err)) => !is_payment_not_found_error(&lookup_err),
                    };

                    if !may_have_locked_tlc {
                        clear_withhold_and_inflight(&guard.ctx).await;
                        guard.disarm();
                        drop(lifecycle_guard);
                    } else {
                        guard.mark_payment_dispatched();
                        guard.release_rebalance_read();
                        drop(lifecycle_guard);
                        let ctx_cleanup = guard.ctx.clone();
                        guard.disarm();
                        tokio::spawn(async move {
                            compensate_aborted_simulation(&ctx_cleanup, true).await;
                        });
                    }
                    Err(err)
                }
            }
        })
        .await;

        match join_res {
            Ok(Ok(())) => Ok(DemoTimeoutOutcome {
                status: "SimulatingTimeout",
            }),
            Ok(Err(err)) => Err(err),
            Err(join_err) => Err(DomainError::Internal(format!(
                "demo-timeout dispatch task panicked for {drop_id}: {join_err}"
            ))),
        }
    }
}

async fn run_bounded_simulation(
    mut guard: TimeoutSimulationGuard,
    hold_duration: Duration,
    overall_deadline: Duration,
) {
    let timed = tokio::time::timeout(overall_deadline, async {
        run_simulation_inner(&mut guard, hold_duration).await
    })
    .await;

    match timed {
        Ok(true) => {
            guard.disarm();
        }
        Ok(false) => {
            guard.release_rebalance_read();
            compensate_aborted_simulation(&guard.ctx, guard.payment_dispatched).await;
            guard.disarm();
        }
        Err(_) => {
            tracing::warn!(
                drop_id = %guard.ctx.drop_id,
                is_demo = true,
                deadline_ms = u64::try_from(overall_deadline.as_millis()).unwrap_or(u64::MAX),
                "demo-timeout simulation breached bounded overall deadline; running compensating cleanup"
            );
            guard.release_rebalance_read();
            compensate_aborted_simulation(&guard.ctx, guard.payment_dispatched).await;
            guard.disarm();
        }
    }
}

async fn run_simulation_inner(guard: &mut TimeoutSimulationGuard, hold_duration: Duration) -> bool {
    let ctx = guard.ctx.clone();
    let wait_start = Instant::now();
    let mut reached_terminal = false;
    let mut skip_hold_sleep = false;
    let mut observed_expired = false;

    loop {
        match ctx.drop_repo.get_drop(&ctx.drop_id).await {
            Ok(Some(rec)) => {
                if rec.expiry_unix != ctx.inflight_key.1 {
                    remove_inflight_if_seq(&ctx).await;
                    return true;
                }
                match rec.status {
                    DropStatus::Held => break,
                    DropStatus::Settled | DropStatus::Cancelled | DropStatus::Expired => {
                        reached_terminal = true;
                        break;
                    }
                    DropStatus::Pending => {}
                }
            }
            Ok(None) => {
                reached_terminal = true;
                break;
            }
            Err(err) => {
                let detail = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    drop_id = %ctx.drop_id,
                    is_demo = true,
                    error = %detail,
                    "demo-timeout failed polling drop status"
                );
            }
        }

        if wait_start.elapsed() >= WATCHER_HELD_GRACE_WINDOW {
            match tokio::time::timeout(
                FALLBACK_GET_INVOICE_TIMEOUT,
                ctx.fiber_gateway.seller_get_invoice(&ctx.payment_hash),
            )
            .await
            {
                Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Received => {
                    let Ok(lifecycle_lock) =
                        acquire_lifecycle_preserving_rebalance_read(&ctx, guard).await
                    else {
                        return false;
                    };

                    if let Ok(Some(fresh)) = ctx.drop_repo.get_drop(&ctx.drop_id).await {
                        if fresh.expiry_unix != ctx.inflight_key.1 {
                            remove_inflight_if_seq(&ctx).await;
                            return true;
                        }
                        match fresh.status {
                            DropStatus::Pending => {
                                if let Err(err) = ctx
                                    .state_coordinator
                                    .commit_transition_locked(
                                        &lifecycle_lock,
                                        StateTransitionRequest {
                                            drop_id: ctx.drop_id.clone(),
                                            expected_from: vec![DropStatus::Pending],
                                            new_status: DropStatus::Held,
                                            settled_preimage_hex: None,
                                            counter_delta: CounterDelta::None,
                                            updated_at: current_unix_secs(),
                                        },
                                    )
                                    .await
                                {
                                    let detail = redact_sensitive_text(&err.to_string());
                                    tracing::warn!(
                                        drop_id = %ctx.drop_id,
                                        is_demo = true,
                                        error = %detail,
                                        "demo-timeout fallback Pending -> Held commit failed"
                                    );
                                }
                            }
                            DropStatus::Settled | DropStatus::Cancelled | DropStatus::Expired => {
                                reached_terminal = true;
                            }
                            DropStatus::Held => {}
                        }
                    } else {
                        reached_terminal = true;
                    }
                    break;
                }
                Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Expired => {
                    skip_hold_sleep = true;
                    observed_expired = true;
                    break;
                }
                Ok(Ok(inv))
                    if matches!(
                        inv.status,
                        FiberInvoiceStatus::Paid | FiberInvoiceStatus::Cancelled
                    ) =>
                {
                    skip_hold_sleep = true;
                    break;
                }
                Ok(Ok(_)) => {
                    if let Ok(Ok(pay)) = tokio::time::timeout(
                        FALLBACK_GET_INVOICE_TIMEOUT,
                        ctx.fiber_gateway.buyer_get_payment(&ctx.payment_hash),
                    )
                    .await
                        && pay.status == FiberPaymentStatus::Failed
                    {
                        skip_hold_sleep = true;
                        break;
                    }
                }
                Ok(Err(err)) => {
                    let detail = redact_sensitive_text(&err.to_string());
                    tracing::debug!(
                        drop_id = %ctx.drop_id,
                        is_demo = true,
                        error = %detail,
                        "demo-timeout fallback seller_get_invoice transient failure"
                    );
                }
                Err(_) => {}
            }
        }

        tokio::time::sleep(SIMULATION_POLL_INTERVAL).await;
    }

    if reached_terminal {
        clear_withhold_and_inflight(&ctx).await;
        return true;
    }

    if !skip_hold_sleep && !hold_duration.is_zero() {
        tokio::time::sleep(hold_duration).await;
    }

    let Ok(lifecycle_lock) = acquire_lifecycle_preserving_rebalance_read(&ctx, guard).await
    else {
        return false;
    };
    let reacquired_rebalance = guard.rebalance_read.take();

    let fresh = match ctx.drop_repo.get_drop(&ctx.drop_id).await {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            clear_withhold_and_inflight(&ctx).await;
            return true;
        }
        Err(err) => {
            let detail = redact_sensitive_text(&err.to_string());
            tracing::error!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                error = %detail,
                "demo-timeout failed loading drop before cancel; purging K and running compensating cancel"
            );
            ctx.preimage_vault.remove(&ctx.drop_id).await;
            let _ = cancel_invoice_with_bounded_retry(&ctx).await;
            clear_withhold_and_inflight(&ctx).await;
            return true;
        }
    };

    if fresh.expiry_unix != ctx.inflight_key.1 {
        remove_inflight_if_seq(&ctx).await;
        return true;
    }

    if matches!(
        fresh.status,
        DropStatus::Settled | DropStatus::Cancelled | DropStatus::Expired
    ) {
        clear_withhold_and_inflight(&ctx).await;
        return true;
    }

    // Run CAS commit + vault purge + SSE publish inside a non-cancellable task so firing of
    // `overall_deadline` mid-commit cannot split SQLite CAS from RAM cleanup and SSE broadcast.
    let ctx_final = ctx.clone();
    let finalize_res = tokio::spawn(async move {
        let _lifecycle_lock = lifecycle_lock;
        let _rebalance_read = reacquired_rebalance;
        cancel_and_finalize_locked(
            &ctx_final,
            &_lifecycle_lock,
            &fresh,
            false,
            observed_expired,
        )
        .await;
    })
    .await;

    finalize_res.is_ok()
}

async fn acquire_lifecycle_preserving_rebalance_read(
    ctx: &SimulationContext,
    guard: &mut TimeoutSimulationGuard,
) -> Result<OwnedMutexGuard<()>, DomainError> {
    // Try non-blocking lifecycle_lock first so uncontended simulations never drop `rebalance_read`
    // and never expose transient TLC-depleted balances to `AutoRebalancer` / `reset-channels`.
    if guard.has_rebalance_read()
        && let Ok(lifecycle_lock) = ctx
            .state_coordinator
            .try_acquire_lifecycle_lock(&ctx.drop_id)
            .await
    {
        return Ok(lifecycle_lock);
    }
    // Contended path: drop rebalance_read BEFORE blocking on `lifecycle_lock` (`AD-6`, `AD-7`, `AD-8`),
    // then re-acquire `rebalance_read` (bounded to REBALANCE_READ_LOCK_TIMEOUT) under `lifecycle_lock`.
    guard.release_rebalance_read();
    let lifecycle_lock = ctx
        .state_coordinator
        .acquire_lifecycle_lock(&ctx.drop_id)
        .await;
    match tokio::time::timeout(
        REBALANCE_READ_LOCK_TIMEOUT,
        ctx.rebalance_lock.clone().read_owned(),
    )
    .await
    {
        Ok(reacquired) => {
            guard.set_rebalance_read(reacquired);
            Ok(lifecycle_lock)
        }
        Err(_) => {
            drop(lifecycle_lock);
            tracing::warn!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                timeout_secs = REBALANCE_READ_LOCK_TIMEOUT.as_secs(),
                "demo-timeout timed out re-acquiring rebalance_lock.read() under lifecycle_lock; aborting without unlocked Fiber mutation"
            );
            Err(DomainError::ServiceUnavailable {
                message: "rebalance lock busy during demo-timeout simulation; deferring cleanup"
                    .to_string(),
                retry_after_secs: Some(5),
            })
        }
    }
}

async fn compensate_aborted_simulation(ctx: &SimulationContext, payment_dispatched: bool) {
    let lifecycle_lock = ctx
        .state_coordinator
        .acquire_lifecycle_lock(&ctx.drop_id)
        .await;
    let Ok(_rebalance_read) = tokio::time::timeout(
        REBALANCE_READ_LOCK_TIMEOUT,
        ctx.rebalance_lock.clone().read_owned(),
    )
    .await
    else {
        tracing::warn!(
            drop_id = %ctx.drop_id,
            is_demo = true,
            payment_dispatched,
            timeout_secs = REBALANCE_READ_LOCK_TIMEOUT.as_secs(),
            "demo-timeout compensation timed out acquiring rebalance_lock.read(); purging K and deferring Fiber cleanup to SettlementWatcher"
        );
        if payment_dispatched {
            ctx.preimage_vault.remove(&ctx.drop_id).await;
        }
        clear_withhold_and_inflight(ctx).await;
        return;
    };

    let fresh = match ctx.drop_repo.get_drop(&ctx.drop_id).await {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            clear_withhold_and_inflight(ctx).await;
            return;
        }
        Err(err) => {
            let detail = redact_sensitive_text(&err.to_string());
            tracing::error!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                error = %detail,
                "demo-timeout compensation failed loading drop; purging K and cancelling invoice"
            );
            ctx.preimage_vault.remove(&ctx.drop_id).await;
            let _ = cancel_invoice_with_bounded_retry(ctx).await;
            clear_withhold_and_inflight(ctx).await;
            return;
        }
    };

    if fresh.expiry_unix != ctx.inflight_key.1 {
        remove_inflight_if_seq(ctx).await;
        return;
    }

    if matches!(fresh.status, DropStatus::Settled | DropStatus::Cancelled) {
        ctx.preimage_vault.remove(&ctx.drop_id).await;
        clear_withhold_and_inflight(ctx).await;
        return;
    }
    if fresh.status == DropStatus::Expired {
        clear_withhold_and_inflight(ctx).await;
        return;
    }

    if !payment_dispatched && fresh.status == DropStatus::Pending {
        let confirmed_no_payment = match tokio::time::timeout(
            FALLBACK_GET_INVOICE_TIMEOUT,
            ctx.fiber_gateway.seller_get_invoice(&ctx.payment_hash),
        )
        .await
        {
            Ok(Ok(inv)) if inv.status == FiberInvoiceStatus::Open => {
                match tokio::time::timeout(
                    DEMO_PAY_GET_PAYMENT_TIMEOUT,
                    ctx.fiber_gateway.buyer_get_payment(&ctx.payment_hash),
                )
                .await
                {
                    Ok(Ok(pay)) => pay.status == FiberPaymentStatus::Failed,
                    Ok(Err(err)) => is_payment_not_found_error(&err),
                    Err(_) => false,
                }
            }
            _ => false,
        };

        if confirmed_no_payment {
            clear_withhold_and_inflight(ctx).await;
            return;
        }
    }

    cancel_and_finalize_locked(ctx, &lifecycle_lock, &fresh, true, false).await;
}

enum CancelRetryOutcome {
    Cancelled,
    NonTransientRpcError,
    TransientExhausted,
}

async fn cancel_invoice_with_bounded_retry(ctx: &SimulationContext) -> CancelRetryOutcome {
    let deadline = Instant::now() + CANCEL_SLA_DURATION;
    for attempt in 0..MAX_CANCEL_ATTEMPTS {
        let now = Instant::now();
        if now >= deadline {
            return CancelRetryOutcome::TransientExhausted;
        }
        let budget = deadline.saturating_duration_since(now);
        match tokio::time::timeout(
            budget,
            ctx.fiber_gateway.seller_cancel_invoice(&ctx.payment_hash),
        )
        .await
        {
            Ok(Ok(())) => return CancelRetryOutcome::Cancelled,
            Ok(Err(err)) => {
                let scrubbed = redact_sensitive_text(&err.to_string());
                let transient = is_transient_fiber_transport_error(&err);
                tracing::warn!(
                    drop_id = %ctx.drop_id,
                    is_demo = true,
                    attempt = attempt + 1,
                    transient,
                    error = %scrubbed,
                    "demo-timeout seller_cancel_invoice failed"
                );
                if !transient {
                    return CancelRetryOutcome::NonTransientRpcError;
                }
            }
            Err(_) => {
                tracing::warn!(
                    drop_id = %ctx.drop_id,
                    is_demo = true,
                    attempt = attempt + 1,
                    "demo-timeout seller_cancel_invoice exceeded 3s SLA budget"
                );
                return CancelRetryOutcome::TransientExhausted;
            }
        }

        if attempt + 1 < MAX_CANCEL_ATTEMPTS {
            let rem = deadline.saturating_duration_since(Instant::now());
            let sleep_for = CANCEL_RETRY_BACKOFF.min(rem);
            if sleep_for.is_zero() {
                return CancelRetryOutcome::TransientExhausted;
            }
            tokio::time::sleep(sleep_for).await;
        }
    }
    CancelRetryOutcome::TransientExhausted
}

async fn cancel_and_finalize_locked(
    ctx: &SimulationContext,
    lifecycle_lock: &OwnedMutexGuard<()>,
    fresh: &DropRecord,
    is_compensation: bool,
    observed_expired: bool,
) {
    let mut had_locked_tlc = fresh.status == DropStatus::Held;
    let mut target_status_override = observed_expired.then_some(DropStatus::Expired);

    if !had_locked_tlc
        && let Ok(Ok(inv)) = tokio::time::timeout(
            FALLBACK_GET_INVOICE_TIMEOUT,
            ctx.fiber_gateway.seller_get_invoice(&ctx.payment_hash),
        )
        .await
    {
        match inv.status {
            FiberInvoiceStatus::Received => {
                had_locked_tlc = true;
            }
            FiberInvoiceStatus::Paid => {
                try_reconcile_paid_locked(ctx, lifecycle_lock, fresh).await;
                clear_withhold_and_inflight(ctx).await;
                return;
            }
            FiberInvoiceStatus::Expired => {
                target_status_override = Some(DropStatus::Expired);
            }
            FiberInvoiceStatus::Open | FiberInvoiceStatus::Cancelled => {}
        }
    }

    match cancel_invoice_with_bounded_retry(ctx).await {
        CancelRetryOutcome::Cancelled => {
            let final_status = target_status_override.unwrap_or(DropStatus::Cancelled);
            commit_cancelled_or_expired_locked(ctx, lifecycle_lock, final_status, had_locked_tlc)
                .await;
        }
        CancelRetryOutcome::NonTransientRpcError => {
            let inv_status = tokio::time::timeout(
                FALLBACK_GET_INVOICE_TIMEOUT,
                ctx.fiber_gateway.seller_get_invoice(&ctx.payment_hash),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .map(|s| s.status);

            match inv_status {
                Some(FiberInvoiceStatus::Paid) => {
                    try_reconcile_paid_locked(ctx, lifecycle_lock, fresh).await;
                }
                Some(FiberInvoiceStatus::Expired) => {
                    commit_cancelled_or_expired_locked(
                        ctx,
                        lifecycle_lock,
                        DropStatus::Expired,
                        had_locked_tlc,
                    )
                    .await;
                }
                Some(FiberInvoiceStatus::Cancelled) => {
                    commit_cancelled_or_expired_locked(
                        ctx,
                        lifecycle_lock,
                        DropStatus::Cancelled,
                        had_locked_tlc,
                    )
                    .await;
                }
                Some(FiberInvoiceStatus::Received) => {
                    ctx.preimage_vault.remove(&ctx.drop_id).await;
                    tracing::error!(
                        drop_id = %ctx.drop_id,
                        is_demo = true,
                        is_compensation,
                        "demo-timeout could not finalize cancel_invoice on Received TLC; purged K and deferred to SettlementWatcher"
                    );
                }
                Some(FiberInvoiceStatus::Open) | None => {
                    if had_locked_tlc {
                        ctx.preimage_vault.remove(&ctx.drop_id).await;
                    }
                    tracing::error!(
                        drop_id = %ctx.drop_id,
                        is_demo = true,
                        is_compensation,
                        had_locked_tlc,
                        "demo-timeout non-transient cancel failure left invoice Open/unknown; deferred to SettlementWatcher"
                    );
                }
            }
        }
        CancelRetryOutcome::TransientExhausted => {
            if had_locked_tlc {
                // Purge K before clearing withhold_settle so SettlementWatcher cannot settle a locked
                // Held TLC on the next 500ms tick and instead retries cancel_invoice.
                ctx.preimage_vault.remove(&ctx.drop_id).await;
            }
            tracing::error!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                is_compensation,
                had_locked_tlc,
                "demo-timeout exhausted 3s cancel_invoice retries; deferred to SettlementWatcher"
            );
        }
    }

    clear_withhold_and_inflight(ctx).await;
}

async fn commit_cancelled_or_expired_locked(
    ctx: &SimulationContext,
    lifecycle_lock: &OwnedMutexGuard<()>,
    new_status: DropStatus,
    had_locked_tlc: bool,
) {
    let counter_delta = if had_locked_tlc {
        CounterDelta::AutoRefund
    } else {
        CounterDelta::None
    };

    match ctx
        .state_coordinator
        .commit_transition_locked(
            lifecycle_lock,
            StateTransitionRequest {
                drop_id: ctx.drop_id.clone(),
                expected_from: vec![DropStatus::Pending, DropStatus::Held],
                new_status,
                settled_preimage_hex: None,
                counter_delta,
                updated_at: current_unix_secs(),
            },
        )
        .await
    {
        Ok(true) => {
            // Ensure K + withhold_settle are purged even if target status was Expired with reissue on.
            ctx.preimage_vault.remove(&ctx.drop_id).await;
            tracing::info!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                status = ?new_status,
                had_locked_tlc,
                "demo-timeout completed refund lifecycle transition"
            );
        }
        Ok(false) => {
            ctx.preimage_vault
                .set_withhold_settle(&ctx.drop_id, false)
                .await;
        }
        Err(err) => {
            ctx.preimage_vault.remove(&ctx.drop_id).await;
            let detail = redact_sensitive_text(&err.to_string());
            tracing::error!(
                drop_id = %ctx.drop_id,
                is_demo = true,
                error = %detail,
                "demo-timeout failed committing terminal refund transition"
            );
        }
    }
}

async fn try_reconcile_paid_locked(
    ctx: &SimulationContext,
    lifecycle_lock: &OwnedMutexGuard<()>,
    fresh: &DropRecord,
) {
    let fee_base_delta = match parse_fee_base(&fresh.drop_id, &fresh.fee_base) {
        Ok(val) => val,
        Err(err) => {
            tracing::warn!(
                drop_id = %fresh.drop_id,
                is_demo = true,
                error = %err,
                "demo-timeout failed parsing fee_base during Paid reconciliation"
            );
            return;
        }
    };

    let preimage_hex: Option<Zeroizing<String>> = recover_settled_preimage_with_vault(
        Some(&ctx.preimage_vault),
        &ctx.fiber_gateway,
        &fresh.drop_id,
        &fresh.payment_hash,
        FALLBACK_GET_INVOICE_TIMEOUT,
    )
    .await
    .ok();

    let Some(hex_val) = preimage_hex else {
        tracing::warn!(
            drop_id = %fresh.drop_id,
            is_demo = true,
            "demo-timeout found already-Paid invoice but could not recover preimage K"
        );
        return;
    };

    if let Err(err) = ctx
        .state_coordinator
        .commit_transition_locked(
            lifecycle_lock,
            StateTransitionRequest {
                drop_id: fresh.drop_id.clone(),
                expected_from: vec![DropStatus::Pending, DropStatus::Held],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some((*hex_val).clone()),
                counter_delta: CounterDelta::Settled { fee_base_delta },
                updated_at: current_unix_secs(),
            },
        )
        .await
    {
        let detail = redact_sensitive_text(&err.to_string());
        tracing::warn!(
            drop_id = %fresh.drop_id,
            is_demo = true,
            error = %detail,
            "demo-timeout failed reconciling already-Paid invoice"
        );
    }
}

async fn clear_withhold_and_inflight(ctx: &SimulationContext) {
    if ctx.withhold_armed.load(Ordering::SeqCst) {
        ctx.preimage_vault
            .set_withhold_settle(&ctx.drop_id, false)
            .await;
    }
    remove_inflight_if_seq(ctx).await;
}

async fn remove_inflight_if_seq(ctx: &SimulationContext) {
    let Some(target_seq) = *ctx.inflight_seq.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let mut guard = ctx.demo_pay_inflight.lock().await;
    if guard
        .entries
        .get(&ctx.inflight_key)
        .is_some_and(|entry| entry.seq == target_seq)
    {
        guard.entries.remove(&ctx.inflight_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use tokio::sync::{Notify, RwLock};

    use crate::adapters::ram_vault::RamPreimageVault;
    use crate::adapters::sqlite::SqliteDropRepository;
    use crate::application::drop_service::DemoPayInflightEntry;
    use crate::domain::crypto::sha256_hex;
    use crate::domain::models::{
        HoldInvoiceCreated, HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult,
    };

    struct AbortTestGateway {
        cancel_calls: AtomicUsize,
        invoice_cancelled: AtomicBool,
    }

    impl AbortTestGateway {
        fn new() -> Self {
            Self {
                cancel_calls: AtomicUsize::new(0),
                invoice_cancelled: AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl FiberGateway for AbortTestGateway {
        async fn seller_new_hold_invoice(
            &self,
            _params: HoldInvoiceParams,
        ) -> Result<HoldInvoiceCreated, DomainError> {
            Ok(HoldInvoiceCreated {
                hold_invoice: "fib1test".to_string(),
            })
        }

        async fn seller_get_invoice(
            &self,
            _payment_hash_hex: &str,
        ) -> Result<InvoiceState, DomainError> {
            let status = if self.invoice_cancelled.load(Ordering::SeqCst) {
                FiberInvoiceStatus::Cancelled
            } else {
                FiberInvoiceStatus::Received
            };
            Ok(InvoiceState {
                status,
                tlc_expiry_unix: Some(current_unix_secs() + 3_600),
            })
        }

        async fn seller_settle_invoice(
            &self,
            _payment_hash_hex: &str,
            _preimage: &Zeroizing<[u8; 32]>,
        ) -> Result<(), DomainError> {
            Ok(())
        }

        async fn seller_cancel_invoice(&self, _payment_hash_hex: &str) -> Result<(), DomainError> {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
            self.invoice_cancelled.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn buyer_send_payment(
            &self,
            _invoice: &str,
            _max_fee_amount: u64,
            _max_fee_rate: u64,
        ) -> Result<PaymentResult, DomainError> {
            Ok(PaymentResult {
                status: FiberPaymentStatus::Inflight,
                fee_base: Some(150_000),
                payment_preimage_hex: None,
            })
        }

        async fn buyer_get_payment(
            &self,
            _payment_hash_hex: &str,
        ) -> Result<PaymentResult, DomainError> {
            Ok(PaymentResult {
                status: FiberPaymentStatus::Failed,
                fee_base: None,
                payment_preimage_hex: None,
            })
        }

        async fn node_health(&self) -> Vec<NodeHealth> {
            Vec::new()
        }

        async fn execute_reverse_rebalance(
            &self,
            _amount_udt_base: u64,
        ) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn timeout_simulation_guard_cleans_up_on_task_abort() {
        let repo = Arc::new(
            SqliteDropRepository::connect("sqlite::memory:")
                .await
                .expect("sqlite memory"),
        );
        let vault = Arc::new(RamPreimageVault::new());
        let gw = Arc::new(AbortTestGateway::new());
        let repo_dyn: Arc<dyn DropRepository> = repo.clone();
        let vault_dyn: Arc<dyn PreimageVault> = vault.clone();
        let gw_dyn: Arc<dyn FiberGateway> = gw.clone();
        let coordinator = Arc::new(DropStateCoordinator::new(
            Arc::clone(&repo_dyn),
            Arc::clone(&vault_dyn),
            false,
        ));
        let rebalance_lock = Arc::new(RwLock::new(()));
        let demo_pay_inflight = Arc::new(Mutex::new(DemoPayInflightMap::default()));

        let now = current_unix_secs();
        let drop_id = DropId::new();
        let preimage = Zeroizing::new([0x42u8; 32]);
        let payment_hash = sha256_hex(&*preimage);
        let record = DropRecord {
            drop_id: drop_id.clone(),
            is_demo: true,
            status: DropStatus::Held,
            payment_hash: payment_hash.clone(),
            hold_invoice: "fib1hold_abort_test".to_string(),
            seller_token_hash: "a".repeat(64),
            net_udt_base: "10000000".to_string(),
            fee_base: "150000".to_string(),
            buyer_total_base: "10150000".to_string(),
            manifest_json: "{}".to_string(),
            preview_object_key: format!("drops/{drop_id}/preview.webp"),
            preview_content_type: "image/webp".to_string(),
            ciphertext_object_key: format!("drops/{drop_id}/ciphertext.bin"),
            settled_preimage_hex: None,
            expiry_unix: now + 3_600,
            created_at: now,
            updated_at: now,
        };
        repo.insert_drop(&record).await.expect("insert drop");
        vault.insert(&drop_id, preimage).await;
        vault.set_withhold_settle(&drop_id, true).await;

        let inflight_key = (drop_id.clone(), record.expiry_unix);
        demo_pay_inflight.lock().await.entries.insert(
            inflight_key.clone(),
            DemoPayInflightEntry {
                seq: 1,
                kind: DemoInflightKind::DemoTimeout,
            },
        );

        let rebalance_read = rebalance_lock.clone().read_owned().await;
        let ctx = SimulationContext {
            drop_id: drop_id.clone(),
            payment_hash,
            inflight_key: inflight_key.clone(),
            inflight_seq: Arc::new(StdMutex::new(Some(1))),
            withhold_armed: Arc::new(AtomicBool::new(true)),
            drop_repo: Arc::clone(&repo_dyn),
            preimage_vault: Arc::clone(&vault_dyn),
            fiber_gateway: Arc::clone(&gw_dyn),
            state_coordinator: Arc::clone(&coordinator),
            demo_pay_inflight: Arc::clone(&demo_pay_inflight),
            rebalance_lock: Arc::clone(&rebalance_lock),
        };
        let mut guard =
            TimeoutSimulationGuard::new(tokio::runtime::Handle::current(), ctx, rebalance_read);
        guard.mark_payment_dispatched();

        let entered = Arc::new(Notify::new());
        let entered_clone = Arc::clone(&entered);
        let handle = tokio::spawn(async move {
            let _guard = guard;
            entered_clone.notify_one();
            std::future::pending::<()>().await;
        });

        entered.notified().await;
        handle.abort();
        let _ = handle.await;

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let rec = repo.get_drop(&drop_id).await.unwrap().unwrap();
            let withhold = vault.is_withhold_settle(&drop_id).await;
            let inflight_empty = demo_pay_inflight.lock().await.entries.is_empty();
            if rec.status == DropStatus::Cancelled && !withhold && inflight_empty {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for RAII Drop guard abort cleanup (status={:?}, withhold={}, inflight_empty={})",
                rec.status,
                withhold,
                inflight_empty
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert_eq!(gw.cancel_calls.load(Ordering::SeqCst), 1);
        assert!(vault.get(&drop_id).await.is_none());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            1
        );
        assert!(
            rebalance_lock.try_write().is_ok(),
            "rebalance_lock must be released after RAII cleanup completes"
        );
    }
}
