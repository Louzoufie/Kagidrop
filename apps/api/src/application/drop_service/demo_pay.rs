use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::Mutex;

use crate::application::config::DEFAULT_MAX_FEE_RATE_PPM;
use crate::application::state_coordinator::{
    current_unix_secs, is_payment_not_found_error, is_ttl_expired, parse_fee_base,
};
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropRecord, DropStatus, FiberPaymentStatus};

use super::{
    DEMO_PAY_GET_PAYMENT_TIMEOUT, DEMO_PAY_INFLIGHT_PRUNE_THRESHOLD,
    DEMO_PAY_MAX_FEE_OVERHEAD_BASE, DEMO_PAY_PRUNE_COOLDOWN, DemoInflightKind,
    DemoPayInflightEntry, DemoPayInflightMap, DropService,
};

impl DropService {
    /// Initiates a Mode B single-flight `demo-pay` via `Buyer fnn` `send_payment` using the
    /// current system Unix timestamp (`FR-10`, `AD-3`, `AD-7`, `P1-020`).
    pub async fn demo_pay(&self, raw_id: &str) -> Result<(), DomainError> {
        self.demo_pay_at(raw_id, current_unix_secs()).await
    }

    /// Initiates a Mode B single-flight `demo-pay` enforcing TTL/expiry bounds at `now_unix`.
    ///
    /// Lock ordering invariant: always acquires per-drop `lifecycle_lock` BEFORE `rebalance_lock.read()`.
    pub async fn demo_pay_at(&self, raw_id: &str, now_unix: i64) -> Result<(), DomainError> {
        let drop_id = DropId::parse(raw_id)
            .map_err(|_| DomainError::NotFound("Requested drop was not found".to_string()))?;

        // 1. Non-blocking per-drop single-flight lock BEFORE waiting on rebalance_lock.
        let lifecycle_guard = self
            .state_coordinator
            .try_acquire_lifecycle_lock(&drop_id)
            .await
            .map_err(|_| {
                DomainError::AlreadyInflight(format!(
                    "drop {drop_id} already has a payment or lifecycle transition in flight"
                ))
            })?;

        // 2. Load record and enforce existence, 7-day TTL, Pending status, and expiry safety margin.
        let Some(record) = self.drop_repo.get_drop(&drop_id).await? else {
            self.remove_demo_pay_inflight_for_drop(&drop_id).await;
            return Err(DomainError::NotFound(
                "Requested drop was not found".to_string(),
            ));
        };

        self.validate_demo_action_window(&record, now_unix, "demo-pay")
            .await?;

        let inflight_key = (drop_id.clone(), record.expiry_unix);

        // 3. Sequential sub-500ms duplicate guard keyed by `(DropId, expiry_unix)`.
        self.check_and_prune_demo_inflight(
            &drop_id,
            &record.payment_hash,
            &inflight_key,
            now_unix,
            "demo-pay",
        )
        .await?;

        let fee_base = parse_fee_base(&record.drop_id, &record.fee_base)?;
        let max_fee_amount = fee_base.saturating_add(DEMO_PAY_MAX_FEE_OVERHEAD_BASE);

        // 4. Acquire rebalance_lock.read() strictly AFTER lifecycle_lock (`P1-020`), then re-check
        //    TTL/expiry/safety margin before inserting into demo_pay_inflight so time spent waiting
        //    on a circular rebalance cannot send payment past the safe settlement window.
        let wait_start = Instant::now();
        let rebalance_read = self.rebalance_lock.clone().read_owned().await;
        let waited_secs = i64::try_from(wait_start.elapsed().as_secs()).unwrap_or(i64::MAX);
        let now_after = now_unix.saturating_add(waited_secs);
        self.validate_demo_action_window(&record, now_after, "demo-pay")
            .await?;

        self.insert_demo_inflight(inflight_key.clone(), DemoInflightKind::DemoPay)
            .await;

        let fiber_gateway = Arc::clone(&self.fiber_gateway);
        let demo_pay_inflight = Arc::clone(&self.demo_pay_inflight);
        let hold_invoice = record.hold_invoice;
        let payment_hash = record.payment_hash;
        let drop_id_for_task = drop_id.clone();
        let inflight_key_for_task = inflight_key.clone();

        // Execute send_payment + failure cleanup in a non-cancellable task holding the owned locks
        // so HTTP client disconnects mid-RPC cannot strand locks or demo_pay_inflight state.
        let join_res = tokio::spawn(async move {
            let _lifecycle_guard = lifecycle_guard;
            let _rebalance_read = rebalance_read;

            match fiber_gateway
                .buyer_send_payment(&hold_invoice, max_fee_amount, DEFAULT_MAX_FEE_RATE_PPM)
                .await
            {
                Ok(result) if result.status == FiberPaymentStatus::Failed => {
                    demo_pay_inflight
                        .lock()
                        .await
                        .entries
                        .remove(&inflight_key_for_task);
                    Err(DomainError::UpstreamRpc(format!(
                        "[fnn-buyer] send_payment failed immediately for {drop_id_for_task}"
                    )))
                }
                Ok(_) => Ok(()),
                Err(err) => {
                    let check = tokio::time::timeout(
                        DEMO_PAY_GET_PAYMENT_TIMEOUT,
                        fiber_gateway.buyer_get_payment(&payment_hash),
                    )
                    .await;
                    let keep_inflight = match check {
                        Ok(Ok(res)) => res.status != FiberPaymentStatus::Failed,
                        Err(_) => true,
                        Ok(Err(lookup_err)) => !is_payment_not_found_error(&lookup_err),
                    };
                    if !keep_inflight {
                        demo_pay_inflight
                            .lock()
                            .await
                            .entries
                            .remove(&inflight_key_for_task);
                    }
                    Err(err)
                }
            }
        })
        .await;

        match join_res {
            Ok(result) => result,
            Err(join_err) => {
                self.demo_pay_inflight
                    .lock()
                    .await
                    .entries
                    .remove(&inflight_key);
                Err(DomainError::Internal(format!(
                    "demo-pay task panicked for {drop_id}: {join_err}"
                )))
            }
        }
    }

    pub(super) async fn validate_demo_action_window(
        &self,
        record: &DropRecord,
        now_unix: i64,
        action_name: &str,
    ) -> Result<(), DomainError> {
        if is_ttl_expired(record.created_at, self.config.blob_ttl_secs, now_unix) {
            self.remove_demo_pay_inflight_for_drop(&record.drop_id).await;
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if record.status != DropStatus::Pending {
            self.remove_demo_pay_inflight_for_drop(&record.drop_id).await;
            return Err(DomainError::Conflict(format!(
                "drop {} cannot initiate {action_name} from status {:?}",
                record.drop_id, record.status
            )));
        }

        if now_unix >= record.expiry_unix {
            self.remove_demo_pay_inflight_for_drop(&record.drop_id).await;
            return Err(DomainError::Conflict(
                "Hold Invoice has already expired".to_string(),
            ));
        }

        let margin_secs =
            i64::try_from(self.config.settle_safety_margin_secs).unwrap_or(i64::MAX);
        if now_unix.saturating_add(margin_secs) >= record.expiry_unix {
            return Err(DomainError::Conflict(
                "Hold Invoice is too close to expiry cutoff to settle safely".to_string(),
            ));
        }

        Ok(())
    }

    pub(super) async fn check_and_prune_demo_inflight(
        &self,
        drop_id: &DropId,
        payment_hash: &str,
        inflight_key: &(DropId, i64),
        now_unix: i64,
        action_name: &str,
    ) -> Result<(), DomainError> {
        let (existing_kind, prune_cutoff_seq) = {
            let mut guard = self.demo_pay_inflight.lock().await;
            if guard.entries.len() >= DEMO_PAY_INFLIGHT_PRUNE_THRESHOLD {
                guard.entries.retain(|(_, exp), entry| {
                    now_unix < *exp || entry.kind == DemoInflightKind::DemoTimeout
                });
            }
            let kind = guard.entries.get(inflight_key).map(|entry| entry.kind);
            let should_prune = guard.entries.len() >= DEMO_PAY_INFLIGHT_PRUNE_THRESHOLD
                && guard
                    .last_prune
                    .is_none_or(|t| t.elapsed() >= DEMO_PAY_PRUNE_COOLDOWN);
            let cutoff_seq = if should_prune {
                Some(guard.next_seq)
            } else {
                None
            };
            (kind, cutoff_seq)
        };

        match existing_kind {
            Some(DemoInflightKind::DemoTimeout) => {
                return Err(DomainError::AlreadyInflight(format!(
                    "drop {drop_id} demo-timeout simulation is already in flight"
                )));
            }
            Some(DemoInflightKind::DemoPay) => {
                let check = tokio::time::timeout(
                    DEMO_PAY_GET_PAYMENT_TIMEOUT,
                    self.fiber_gateway.buyer_get_payment(payment_hash),
                )
                .await;
                match check {
                    Ok(Ok(res)) if res.status == FiberPaymentStatus::Failed => {
                        let mut guard = self.demo_pay_inflight.lock().await;
                        if guard
                            .entries
                            .get(inflight_key)
                            .is_some_and(|e| e.kind == DemoInflightKind::DemoPay)
                        {
                            guard.entries.remove(inflight_key);
                        }
                    }
                    Ok(Err(err)) if is_payment_not_found_error(&err) => {
                        let mut guard = self.demo_pay_inflight.lock().await;
                        if guard
                            .entries
                            .get(inflight_key)
                            .is_some_and(|e| e.kind == DemoInflightKind::DemoPay)
                        {
                            guard.entries.remove(inflight_key);
                        }
                    }
                    Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                        return Err(DomainError::AlreadyInflight(format!(
                            "drop {drop_id} {action_name} is already in flight"
                        )));
                    }
                }
            }
            None => {}
        }

        if let Some(cutoff_seq) = prune_cutoff_seq
            && let Ok(active_drops) = self.drop_repo.list_active_drops().await
        {
            let active_pending: HashSet<(DropId, i64)> = active_drops
                .into_iter()
                .filter(|d| {
                    d.status == DropStatus::Pending
                        && !is_ttl_expired(d.created_at, self.config.blob_ttl_secs, now_unix)
                })
                .map(|d| (d.drop_id, d.expiry_unix))
                .collect();
            let mut guard = self.demo_pay_inflight.lock().await;
            guard.last_prune = Some(Instant::now());
            guard.entries.retain(|key, entry| {
                entry.seq >= cutoff_seq
                    || entry.kind == DemoInflightKind::DemoTimeout
                    || active_pending.contains(key)
            });
        }

        Ok(())
    }

    pub(super) async fn insert_demo_inflight(
        &self,
        inflight_key: (DropId, i64),
        kind: DemoInflightKind,
    ) -> u64 {
        insert_inflight_entry_in_map(&self.demo_pay_inflight, inflight_key, kind).await
    }

    pub(super) async fn remove_inflight_for_drop(&self, drop_id: &DropId) {
        self.demo_pay_inflight
            .lock()
            .await
            .entries
            .retain(|(id, _), _| id != drop_id);
    }

    pub(super) async fn remove_demo_pay_inflight_for_drop(&self, drop_id: &DropId) {
        self.demo_pay_inflight
            .lock()
            .await
            .entries
            .retain(|(id, _), entry| id != drop_id || entry.kind == DemoInflightKind::DemoTimeout);
    }
}

pub(super) async fn insert_inflight_entry_in_map(
    inflight_map: &Arc<Mutex<DemoPayInflightMap>>,
    inflight_key: (DropId, i64),
    kind: DemoInflightKind,
) -> u64 {
    let mut guard = inflight_map.lock().await;
    let seq = guard.next_seq;
    guard.next_seq = guard.next_seq.saturating_add(1);
    guard
        .entries
        .insert(inflight_key, DemoPayInflightEntry { seq, kind });
    seq
}
