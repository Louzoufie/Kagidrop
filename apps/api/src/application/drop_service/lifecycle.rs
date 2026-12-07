//! `Pending`-only Seller drop cancellation and conditional `Expired` Hold Invoice reissue (`FR-5`, `FR-13`, `AD-3`, `AD-6`).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use tokio::sync::OwnedMutexGuard;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::{DEFAULT_FINAL_EXPIRY_DELTA_MS, MAX_JS_SAFE_INTEGER};
use crate::application::state_coordinator::{
    StateTransitionRequest, current_unix_secs, is_payment_not_found_error,
    is_transient_fiber_transport_error, is_ttl_expired, parse_fee_base,
    recover_settled_preimage_with_vault,
};
use crate::domain::attest::sign_manifest;
use crate::domain::crypto::{sha256_hex, verify_seller_token};
use crate::domain::error::DomainError;
use crate::domain::models::{
    AttestationManifest, DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus,
    HoldInvoiceParams,
};
use crate::domain::ports::{CounterDelta, FiberGateway};

use super::{DemoInflightKind, DropService};

const LIFECYCLE_RPC_SLA_TIMEOUT: Duration = Duration::from_secs(3);

/// Output returned on successful conditional `Expired` Hold Invoice reissue (`HTTP 200`).
#[derive(Clone, PartialEq, Eq)]
pub struct ReissueDropOutput {
    pub hold_invoice: String,
    pub expires_at: i64,
    pub manifest: AttestationManifest,
}

impl fmt::Debug for ReissueDropOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReissueDropOutput")
            .field("drop_id", &self.manifest.drop_id)
            .field("expires_at", &self.expires_at)
            .field("hold_invoice_len", &self.hold_invoice.len())
            .finish()
    }
}

fn remaining_sla_budget(
    deadline: tokio::time::Instant,
    op: &str,
    drop_id: &DropId,
) -> Result<Duration, DomainError> {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return Err(DomainError::UpstreamRpc(format!(
            "[fnn-seller] {op} exceeded 3s SLA cancelling drop {drop_id}"
        )));
    }
    Ok(deadline.saturating_duration_since(now))
}

fn validate_seller_token_input(seller_token: &str) -> Result<&str, DomainError> {
    let trimmed = seller_token.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(DomainError::Unauthorized(
            "missing or malformed X-Seller-Token".to_string(),
        ));
    }
    Ok(trimmed)
}

impl DropService {
    /// Executes `Pending`-only Seller drop cancellation using the current system Unix timestamp.
    pub async fn cancel_drop(&self, raw_id: &str, seller_token: &str) -> Result<(), DomainError> {
        self.cancel_drop_at(raw_id, seller_token, current_unix_secs())
            .await
    }

    /// Executes `Pending`-only Seller drop cancellation under per-drop `lifecycle_lock` at `now_unix`.
    pub async fn cancel_drop_at(
        &self,
        raw_id: &str,
        seller_token: &str,
        now_unix: i64,
    ) -> Result<(), DomainError> {
        let trimmed_token = validate_seller_token_input(seller_token)?;
        let drop_id = DropId::parse(raw_id)
            .map_err(|_| DomainError::NotFound("Requested drop was not found".to_string()))?;

        // Pre-lock TTL & constant-time token check so unauthenticated callers cannot starve lifecycle_lock.
        let initial = self
            .drop_repo
            .get_drop(&drop_id)
            .await?
            .ok_or_else(|| DomainError::NotFound("Requested drop was not found".to_string()))?;

        if is_ttl_expired(initial.created_at, self.config.blob_ttl_secs, now_unix) {
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if !verify_seller_token(trimmed_token, &initial.seller_token_hash) {
            return Err(DomainError::Forbidden(
                "X-Seller-Token does not match this drop".to_string(),
            ));
        }

        let lifecycle_lock = self.state_coordinator.acquire_lifecycle_lock(&drop_id).await;

        let record = self
            .drop_repo
            .get_drop(&drop_id)
            .await?
            .ok_or_else(|| DomainError::NotFound("Requested drop was not found".to_string()))?;

        if is_ttl_expired(record.created_at, self.config.blob_ttl_secs, now_unix) {
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if !verify_seller_token(trimmed_token, &record.seller_token_hash) {
            return Err(DomainError::Forbidden(
                "X-Seller-Token does not match this drop".to_string(),
            ));
        }

        if record.status != DropStatus::Pending {
            return Err(DomainError::Conflict(format!(
                "drop {} cannot be cancelled from status {:?}",
                record.drop_id, record.status
            )));
        }

        let sla_deadline = tokio::time::Instant::now() + LIFECYCLE_RPC_SLA_TIMEOUT;
        self.check_cancel_inflight_conflict(&record, sla_deadline)
            .await?;

        let get_invoice_budget = remaining_sla_budget(sla_deadline, "get_invoice", &record.drop_id)?;
        let invoice_state = match tokio::time::timeout(
            get_invoice_budget,
            self.fiber_gateway.seller_get_invoice(&record.payment_hash),
        )
        .await
        {
            Ok(Ok(state)) => state,
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                return Err(DomainError::UpstreamRpc(format!(
                    "[fnn-seller] get_invoice exceeded 3s SLA cancelling drop {}",
                    record.drop_id
                )));
            }
        };

        if let Some(conflict_err) = self
            .reconcile_non_open_or_expired_cancel_state(
                &lifecycle_lock,
                &record,
                invoice_state.status,
                sla_deadline,
                now_unix,
            )
            .await?
        {
            return Err(conflict_err);
        }

        let cancel_budget = remaining_sla_budget(sla_deadline, "cancel_invoice", &record.drop_id)?;
        match tokio::time::timeout(
            cancel_budget,
            self.fiber_gateway.seller_cancel_invoice(&record.payment_hash),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if !is_transient_fiber_transport_error(&err) {
                    let rem = sla_deadline.saturating_duration_since(tokio::time::Instant::now());
                    if !rem.is_zero()
                        && let Ok(Ok(raced_state)) = tokio::time::timeout(
                            rem,
                            self.fiber_gateway.seller_get_invoice(&record.payment_hash),
                        )
                        .await
                        && let Some(conflict_err) = self
                            .reconcile_non_open_or_expired_cancel_state(
                                &lifecycle_lock,
                                &record,
                                raced_state.status,
                                sla_deadline,
                                now_unix,
                            )
                            .await?
                    {
                        return Err(conflict_err);
                    }
                }
                return Err(err);
            }
            Err(_) => {
                return Err(DomainError::UpstreamRpc(format!(
                    "[fnn-seller] cancel_invoice exceeded 3s SLA cancelling drop {}",
                    record.drop_id
                )));
            }
        }

        let committed = self
            .state_coordinator
            .commit_transition_locked(
                &lifecycle_lock,
                StateTransitionRequest {
                    drop_id: record.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending],
                    new_status: DropStatus::Cancelled,
                    settled_preimage_hex: None,
                    counter_delta: CounterDelta::None,
                    updated_at: now_unix,
                },
            )
            .await?;

        if !committed {
            return Err(DomainError::Conflict(format!(
                "drop {} state changed concurrently before cancel commit",
                record.drop_id
            )));
        }

        self.remove_inflight_for_drop(&record.drop_id).await;
        tracing::info!(
            drop_id = %record.drop_id,
            is_demo = record.is_demo,
            "seller cancelled Pending drop cleanly"
        );
        Ok(())
    }

    async fn check_cancel_inflight_conflict(
        &self,
        record: &DropRecord,
        sla_deadline: tokio::time::Instant,
    ) -> Result<(), DomainError> {
        if self.preimage_vault.is_withhold_settle(&record.drop_id).await {
            return Err(DomainError::AlreadyInflight(format!(
                "drop {} has an active demo-timeout simulation in flight",
                record.drop_id
            )));
        }

        let inflight_key = (record.drop_id.clone(), record.expiry_unix);
        let inflight_kind = {
            let guard = self.demo_pay_inflight.lock().await;
            guard.entries.get(&inflight_key).map(|entry| entry.kind)
        };

        match inflight_kind {
            Some(DemoInflightKind::DemoTimeout) => Err(DomainError::AlreadyInflight(format!(
                "drop {} demo-timeout simulation is already in flight",
                record.drop_id
            ))),
            Some(DemoInflightKind::DemoPay) => {
                let rem = remaining_sla_budget(sla_deadline, "get_payment", &record.drop_id)?;
                match tokio::time::timeout(
                    rem,
                    self.fiber_gateway.buyer_get_payment(&record.payment_hash),
                )
                .await
                {
                    Ok(Ok(res)) if res.status == FiberPaymentStatus::Failed => {
                        let mut guard = self.demo_pay_inflight.lock().await;
                        if guard
                            .entries
                            .get(&inflight_key)
                            .is_some_and(|e| e.kind == DemoInflightKind::DemoPay)
                        {
                            guard.entries.remove(&inflight_key);
                        }
                        Ok(())
                    }
                    Ok(Err(err)) if is_payment_not_found_error(&err) => {
                        let mut guard = self.demo_pay_inflight.lock().await;
                        if guard
                            .entries
                            .get(&inflight_key)
                            .is_some_and(|e| e.kind == DemoInflightKind::DemoPay)
                        {
                            guard.entries.remove(&inflight_key);
                        }
                        Ok(())
                    }
                    Ok(Ok(_)) | Ok(Err(_)) | Err(_) => Err(DomainError::AlreadyInflight(format!(
                        "drop {} already has a payment in flight",
                        record.drop_id
                    ))),
                }
            }
            None => Ok(()),
        }
    }

    async fn reconcile_non_open_or_expired_cancel_state(
        &self,
        lifecycle_lock: &OwnedMutexGuard<()>,
        record: &DropRecord,
        invoice_status: FiberInvoiceStatus,
        sla_deadline: tokio::time::Instant,
        now_unix: i64,
    ) -> Result<Option<DomainError>, DomainError> {
        match invoice_status {
            FiberInvoiceStatus::Received => {
                self.state_coordinator
                    .commit_transition_locked(
                        lifecycle_lock,
                        StateTransitionRequest {
                            drop_id: record.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending],
                            new_status: DropStatus::Held,
                            settled_preimage_hex: None,
                            counter_delta: CounterDelta::None,
                            updated_at: now_unix,
                        },
                    )
                    .await?;
                Ok(Some(DomainError::Conflict(format!(
                    "drop {} already has an active Received TLC and cannot be cancelled",
                    record.drop_id
                ))))
            }
            FiberInvoiceStatus::Paid => {
                let rem = sla_deadline.saturating_duration_since(tokio::time::Instant::now());
                let recovered_hex = recover_settled_preimage_with_vault(
                    Some(&self.preimage_vault),
                    &self.fiber_gateway,
                    &record.drop_id,
                    &record.payment_hash,
                    rem,
                )
                .await
                .ok();
                if let Some(preimage_hex) = recovered_hex {
                    let fee_base_delta = parse_fee_base(&record.drop_id, &record.fee_base)?;
                    self.state_coordinator
                        .commit_transition_locked(
                            lifecycle_lock,
                            StateTransitionRequest {
                                drop_id: record.drop_id.clone(),
                                expected_from: vec![DropStatus::Pending],
                                new_status: DropStatus::Settled,
                                settled_preimage_hex: Some((*preimage_hex).clone()),
                                counter_delta: CounterDelta::Settled { fee_base_delta },
                                updated_at: now_unix,
                            },
                        )
                        .await?;
                }
                Ok(Some(DomainError::Conflict(format!(
                    "drop {} invoice is already Paid and cannot be cancelled",
                    record.drop_id
                ))))
            }
            FiberInvoiceStatus::Cancelled => {
                self.state_coordinator
                    .commit_transition_locked(
                        lifecycle_lock,
                        StateTransitionRequest {
                            drop_id: record.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending],
                            new_status: DropStatus::Cancelled,
                            settled_preimage_hex: None,
                            counter_delta: CounterDelta::None,
                            updated_at: now_unix,
                        },
                    )
                    .await?;
                self.remove_inflight_for_drop(&record.drop_id).await;
                Ok(Some(DomainError::Conflict(format!(
                    "drop {} invoice was already Cancelled on Fiber",
                    record.drop_id
                ))))
            }
            FiberInvoiceStatus::Expired => {
                let rem = sla_deadline.saturating_duration_since(tokio::time::Instant::now());
                if !rem.is_zero() {
                    best_effort_cancel_invoice(
                        &self.fiber_gateway,
                        &record.drop_id,
                        &record.payment_hash,
                        rem,
                    )
                    .await;
                }
                self.state_coordinator
                    .commit_transition_locked(
                        lifecycle_lock,
                        StateTransitionRequest {
                            drop_id: record.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending],
                            new_status: DropStatus::Expired,
                            settled_preimage_hex: None,
                            counter_delta: CounterDelta::None,
                            updated_at: now_unix,
                        },
                    )
                    .await?;
                self.remove_inflight_for_drop(&record.drop_id).await;
                Ok(Some(DomainError::Conflict(format!(
                    "drop {} Hold Invoice has expired",
                    record.drop_id
                ))))
            }
            FiberInvoiceStatus::Open if now_unix >= record.expiry_unix => {
                let cancel_budget =
                    remaining_sla_budget(sla_deadline, "cancel_invoice", &record.drop_id)?;
                match tokio::time::timeout(
                    cancel_budget,
                    self.fiber_gateway.seller_cancel_invoice(&record.payment_hash),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => return Err(err),
                    Err(_) => {
                        return Err(DomainError::UpstreamRpc(format!(
                            "[fnn-seller] cancel_invoice exceeded 3s SLA cancelling expired drop {}",
                            record.drop_id
                        )));
                    }
                }
                self.state_coordinator
                    .commit_transition_locked(
                        lifecycle_lock,
                        StateTransitionRequest {
                            drop_id: record.drop_id.clone(),
                            expected_from: vec![DropStatus::Pending],
                            new_status: DropStatus::Expired,
                            settled_preimage_hex: None,
                            counter_delta: CounterDelta::None,
                            updated_at: now_unix,
                        },
                    )
                    .await?;
                self.remove_inflight_for_drop(&record.drop_id).await;
                Ok(Some(DomainError::Conflict(format!(
                    "drop {} Hold Invoice has expired",
                    record.drop_id
                ))))
            }
            FiberInvoiceStatus::Open => Ok(None),
        }
    }

    /// Reissues an `Expired` Hold Invoice when `ENABLE_HOLD_INVOICE_REISSUE=true` and `K` remains in RAM.
    pub async fn reissue_drop(
        &self,
        raw_id: &str,
        seller_token: &str,
    ) -> Result<ReissueDropOutput, DomainError> {
        self.reissue_drop_at(raw_id, seller_token, current_unix_secs())
            .await
    }

    /// Reissues an `Expired` Hold Invoice at `now_unix` under per-drop `lifecycle_lock`.
    pub async fn reissue_drop_at(
        &self,
        raw_id: &str,
        seller_token: &str,
        now_unix: i64,
    ) -> Result<ReissueDropOutput, DomainError> {
        let trimmed_token = validate_seller_token_input(seller_token)?;
        let drop_id = DropId::parse(raw_id)
            .map_err(|_| DomainError::NotFound("Requested drop was not found".to_string()))?;

        // Pre-lock TTL & constant-time token check so unauthenticated callers cannot starve lifecycle_lock.
        let initial = self
            .drop_repo
            .get_drop(&drop_id)
            .await?
            .ok_or_else(|| DomainError::NotFound("Requested drop was not found".to_string()))?;

        if is_ttl_expired(initial.created_at, self.config.blob_ttl_secs, now_unix) {
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if !verify_seller_token(trimmed_token, &initial.seller_token_hash) {
            return Err(DomainError::Forbidden(
                "X-Seller-Token does not match this drop".to_string(),
            ));
        }

        let lifecycle_lock = self.state_coordinator.acquire_lifecycle_lock(&drop_id).await;

        let record = self
            .drop_repo
            .get_drop(&drop_id)
            .await?
            .ok_or_else(|| DomainError::NotFound("Requested drop was not found".to_string()))?;

        if is_ttl_expired(record.created_at, self.config.blob_ttl_secs, now_unix) {
            return Err(DomainError::NotFound(
                "Requested drop has expired".to_string(),
            ));
        }

        if !verify_seller_token(trimmed_token, &record.seller_token_hash) {
            return Err(DomainError::Forbidden(
                "X-Seller-Token does not match this drop".to_string(),
            ));
        }

        if !self.config.can_reissue_enabled {
            return Err(DomainError::NotImplemented(
                "Hold Invoice reissue is disabled (ENABLE_HOLD_INVOICE_REISSUE=false)".to_string(),
            ));
        }

        if record.status != DropStatus::Expired {
            return Err(DomainError::Conflict(format!(
                "drop {} cannot reissue Hold Invoice from status {:?}",
                record.drop_id, record.status
            )));
        }

        if self
            .preimage_vault
            .get(&drop_id)
            .await
            .filter(|k| sha256_hex(&**k) == record.payment_hash)
            .is_none()
        {
            return Err(DomainError::Conflict(
                "Original preimage K is no longer in volatile RAM; recreate drop by re-uploading"
                    .to_string(),
            ));
        }

        // Clamp reissued invoice expiry to remaining 7-day blob TTL so ciphertext cannot disappear
        // while the reissued Hold Invoice is still active.
        let ttl_secs = i64::try_from(self.config.blob_ttl_secs).unwrap_or(i64::MAX);
        let ttl_deadline = record.created_at.saturating_add(ttl_secs);
        let remaining_ttl = ttl_deadline.saturating_sub(now_unix);
        let safety_margin =
            i64::try_from(self.config.settle_safety_margin_secs).unwrap_or(i64::MAX);
        if remaining_ttl <= safety_margin {
            return Err(DomainError::Conflict(format!(
                "drop {} remaining retention TTL is too close to reissue Hold Invoice safely",
                record.drop_id
            )));
        }
        let effective_expiry_secs = self
            .config
            .default_invoice_expiry_secs
            .min(u64::try_from(remaining_ttl).unwrap_or(0));
        let expiry_delta = i64::try_from(effective_expiry_secs).unwrap_or(i64::MAX);
        let new_expiry_unix = now_unix.saturating_add(expiry_delta);
        if new_expiry_unix <= 0 || new_expiry_unix as u64 > MAX_JS_SAFE_INTEGER {
            return Err(DomainError::Internal(
                "computed expiry_unix exceeds JS safe integer bounds".to_string(),
            ));
        }

        let mut manifest: AttestationManifest =
            serde_json::from_str(&record.manifest_json).map_err(|err| {
                DomainError::Internal(format!(
                    "corrupt attestation manifest JSON for {}: {err}",
                    record.drop_id
                ))
            })?;
        manifest.expiry_unix = new_expiry_unix;

        let privkey_bytes = Zeroizing::new(*self.config.worker_ed25519_privkey);
        let signing_key = SigningKey::from_bytes(&privkey_bytes);
        sign_manifest(&mut manifest, &signing_key)?;
        let manifest_json = serde_json::to_string(&manifest).map_err(|err| {
            DomainError::Internal(format!(
                "failed to serialize re-signed manifest for {}: {err}",
                record.drop_id
            ))
        })?;

        let net_udt_base = record.net_udt_base.parse::<u64>().map_err(|err| {
            DomainError::Internal(format!(
                "corrupt net_udt_base for {}: {err}",
                record.drop_id
            ))
        })?;

        let fiber_gateway = Arc::clone(&self.fiber_gateway);
        let state_coordinator = Arc::clone(&self.state_coordinator);
        let demo_pay_inflight = Arc::clone(&self.demo_pay_inflight);
        let udt_type_script = self.config.udt_type_script.clone();
        let payment_hash = record.payment_hash.clone();
        let is_demo = record.is_demo;
        let drop_id_for_task = drop_id.clone();

        // Execute new_invoice + SQLite commit + compensating cancel inside a non-cancellable task
        // holding lifecycle_lock so HTTP client disconnects cannot orphan an Open Hold Invoice.
        let join_res = tokio::spawn(async move {
            let _lifecycle_lock = lifecycle_lock;
            let created = match tokio::time::timeout(
                LIFECYCLE_RPC_SLA_TIMEOUT,
                fiber_gateway.seller_new_hold_invoice(HoldInvoiceParams {
                    amount_udt_base: net_udt_base,
                    payment_hash_hex: payment_hash.clone(),
                    description: format!("KagiDrop #{}", drop_id_for_task.as_str()),
                    expiry_secs: effective_expiry_secs,
                    final_expiry_delta_ms: DEFAULT_FINAL_EXPIRY_DELTA_MS,
                    udt_type_script,
                }),
            )
            .await
            {
                Ok(Ok(created)) => created,
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    best_effort_cancel_invoice(
                        &fiber_gateway,
                        &drop_id_for_task,
                        &payment_hash,
                        LIFECYCLE_RPC_SLA_TIMEOUT,
                    )
                    .await;
                    return Err(DomainError::UpstreamRpc(format!(
                        "[fnn-seller] new_invoice exceeded 3s SLA reissuing drop {drop_id_for_task}"
                    )));
                }
            };

            let committed = match state_coordinator
                .commit_reissue_locked(
                    &_lifecycle_lock,
                    &drop_id_for_task,
                    &created.hold_invoice,
                    &manifest_json,
                    new_expiry_unix,
                    now_unix,
                )
                .await
            {
                Ok(true) => true,
                Ok(false) => {
                    best_effort_cancel_invoice(
                        &fiber_gateway,
                        &drop_id_for_task,
                        &payment_hash,
                        LIFECYCLE_RPC_SLA_TIMEOUT,
                    )
                    .await;
                    false
                }
                Err(err) => {
                    best_effort_cancel_invoice(
                        &fiber_gateway,
                        &drop_id_for_task,
                        &payment_hash,
                        LIFECYCLE_RPC_SLA_TIMEOUT,
                    )
                    .await;
                    return Err(err);
                }
            };

            if !committed {
                return Err(DomainError::Conflict(format!(
                    "drop {drop_id_for_task} state changed concurrently during reissue"
                )));
            }

            demo_pay_inflight
                .lock()
                .await
                .entries
                .retain(|(id, _), _| id != &drop_id_for_task);

            tracing::info!(
                drop_id = %drop_id_for_task,
                is_demo,
                expires_at = new_expiry_unix,
                "reissued Hold Invoice for Expired drop"
            );

            Ok(ReissueDropOutput {
                hold_invoice: created.hold_invoice,
                expires_at: new_expiry_unix,
                manifest,
            })
        })
        .await;

        match join_res {
            Ok(result) => result,
            Err(join_err) => Err(DomainError::Internal(format!(
                "reissue task panicked for {drop_id}: {join_err}"
            ))),
        }
    }
}

async fn best_effort_cancel_invoice(
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    timeout: Duration,
) {
    match tokio::time::timeout(timeout, fiber_gateway.seller_cancel_invoice(payment_hash)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            let detail = redact_sensitive_text(&err.to_string());
            tracing::warn!(
                drop_id = %drop_id,
                error = %detail,
                "best-effort cancel_invoice failed"
            );
        }
        Err(_) => {
            tracing::warn!(
                drop_id = %drop_id,
                "best-effort cancel_invoice exceeded SLA timeout"
            );
        }
    }
}
