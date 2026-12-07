use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use tokio::sync::OwnedSemaphorePermit;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::{DEFAULT_FINAL_EXPIRY_DELTA_MS, MAX_JS_SAFE_INTEGER};
use crate::application::state_coordinator::current_unix_secs;
use crate::domain::attest::{
    AttestInput, AttestOutput, attest_and_encrypt, validate_and_clean_filename,
};
use crate::domain::error::DomainError;
use crate::domain::models::{
    DropId, DropRecord, DropStatus, HoldInvoiceParams, UdtTypeScript,
};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use crate::domain::pricing::calculate_pricing;

use super::{
    AttestationPriorityState, CreateDropInput, CreateDropOutput, DropService,
    WORKER_BUSY_RETRY_AFTER_SECS,
};

const DEMO_NEW_INVOICE_TIMEOUT: Duration = Duration::from_secs(3);

/// RAII guard marking an interactive `POST /api/drops` request as active/waiting so
/// `DemoBootstrapper` yields priority on the 1-slot attestation semaphore.
pub struct InteractivePriorityGuard {
    priority: Arc<AttestationPriorityState>,
}

impl InteractivePriorityGuard {
    fn acquire(priority: Arc<AttestationPriorityState>) -> Self {
        priority
            .active_interactive_uploads
            .fetch_add(1, Ordering::SeqCst);
        Self { priority }
    }
}

impl Drop for InteractivePriorityGuard {
    fn drop(&mut self) {
        self.priority
            .active_interactive_uploads
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl fmt::Debug for InteractivePriorityGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractivePriorityGuard").finish()
    }
}

/// RAII guard held by `DemoBootstrapper` across a single demo slot attestation.
///
/// Clears `demo_attestation_active` and wakes waiting interactive uploads only after the
/// underlying `OwnedSemaphorePermit` has been released.
pub struct DemoPermitGuard {
    permit: Option<OwnedSemaphorePermit>,
    priority: Arc<AttestationPriorityState>,
}

impl Drop for DemoPermitGuard {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.priority
            .demo_attestation_active
            .store(false, Ordering::SeqCst);
        self.priority.demo_released_notify.notify_waiters();
    }
}

impl fmt::Debug for DemoPermitGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DemoPermitGuard")
            .field("holds_permit", &self.permit.is_some())
            .finish()
    }
}

impl DropService {
    /// Attempts non-blocking acquisition of the single-slot attestation `Semaphore`.
    /// Returns [`DomainError::WorkerBusy`] (`HTTP 429` + `Retry-After: 5`) when contended.
    pub fn try_acquire_attestation_permit(&self) -> Result<OwnedSemaphorePermit, DomainError> {
        self.attestation_semaphore
            .clone()
            .try_acquire_owned()
            .map_err(|_| DomainError::WorkerBusy {
                retry_after_secs: WORKER_BUSY_RETRY_AFTER_SECS,
            })
    }

    /// Acquires the 1-slot attestation semaphore for an interactive `POST /api/drops` request.
    ///
    /// If `DemoBootstrapper` currently holds the semaphore, waits up to `max_demo_yield` for the
    /// demo slot to finish and yield; if an interactive upload holds the semaphore, returns
    /// immediate `HTTP 429 WORKER_BUSY` without waiting.
    pub async fn acquire_interactive_attestation_permit(
        &self,
        max_demo_yield: Duration,
    ) -> Result<(InteractivePriorityGuard, OwnedSemaphorePermit), DomainError> {
        let priority_guard =
            InteractivePriorityGuard::acquire(Arc::clone(&self.attestation_priority));
        let deadline = tokio::time::Instant::now() + max_demo_yield;

        loop {
            let mut notified = Box::pin(self.attestation_priority.demo_released_notify.notified());
            notified.as_mut().enable();

            let (permit_opt, demo_active) = {
                let _gate = self
                    .attestation_priority
                    .acquire_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let permit_opt = self.attestation_semaphore.clone().try_acquire_owned().ok();
                let demo_active = if permit_opt.is_none() {
                    self.attestation_priority
                        .demo_attestation_active
                        .load(Ordering::SeqCst)
                } else {
                    false
                };
                (permit_opt, demo_active)
            };

            if let Some(permit) = permit_opt {
                return Ok((priority_guard, permit));
            }

            if !demo_active {
                return Err(DomainError::WorkerBusy {
                    retry_after_secs: WORKER_BUSY_RETRY_AFTER_SECS,
                });
            }

            if tokio::time::Instant::now() >= deadline {
                break;
            }

            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }

        if let Ok(permit) = self.attestation_semaphore.clone().try_acquire_owned() {
            Ok((priority_guard, permit))
        } else {
            Err(DomainError::WorkerBusy {
                retry_after_secs: WORKER_BUSY_RETRY_AFTER_SECS,
            })
        }
    }

    /// Attempts to acquire the 1-slot attestation semaphore for `DemoBootstrapper`, yielding
    /// immediately (`None`) whenever any interactive `POST /api/drops` request is active or waiting.
    pub fn acquire_demo_attestation_permit(&self) -> Option<DemoPermitGuard> {
        let _gate = self
            .attestation_priority
            .acquire_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if self
            .attestation_priority
            .active_interactive_uploads
            .load(Ordering::SeqCst)
            > 0
        {
            return None;
        }

        let permit = self.attestation_semaphore.clone().try_acquire_owned().ok()?;

        self.attestation_priority
            .demo_attestation_active
            .store(true, Ordering::SeqCst);

        Some(DemoPermitGuard {
            permit: Some(permit),
            priority: Arc::clone(&self.attestation_priority),
        })
    }

    /// Executes the full zero-retention attestation, Hold Invoice issuance, blob upload,
    /// volatile `PreimageVault` insertion, and SQLite commit while holding the semaphore permit.
    ///
    /// Runs `attest_and_encrypt` and the post-invoice commit+rollback inside non-cancellable tasks
    /// so client disconnect never frees the 1-slot permit early or leaves orphaned state.
    pub async fn create_drop_with_permit(
        &self,
        permit: OwnedSemaphorePermit,
        input: CreateDropInput,
    ) -> Result<CreateDropOutput, DomainError> {
        self.create_drop_internal(permit, input).await
    }

    /// Executes zero-retention demo drop creation while owning [`DemoPermitGuard`] inside the
    /// non-cancellable attestation and commit tasks, keeping `demo_attestation_active = true`
    /// until the underlying semaphore permit is actually dropped.
    pub async fn create_demo_drop_with_guard(
        &self,
        guard: DemoPermitGuard,
        input: CreateDropInput,
    ) -> Result<CreateDropOutput, DomainError> {
        self.create_drop_internal(guard, input).await
    }

    async fn create_drop_internal<G: Send + 'static>(
        &self,
        permit_guard: G,
        input: CreateDropInput,
    ) -> Result<CreateDropOutput, DomainError> {
        let payload_len = u64::try_from(input.plaintext_buf.len())
            .map_err(|_| DomainError::PayloadTooLarge("payload size overflows u64".to_string()))?;
        if payload_len > self.config.max_upload_bytes {
            return Err(DomainError::PayloadTooLarge(format!(
                "payload size {payload_len} bytes exceeds active MAX_UPLOAD_BYTES ({})",
                self.config.max_upload_bytes
            )));
        }

        let clean_filename = validate_and_clean_filename(&input.filename)?;
        let _ = calculate_pricing(input.net_udt_base)?;

        let now_unix = current_unix_secs();
        let expiry_delta =
            i64::try_from(self.config.default_invoice_expiry_secs).unwrap_or(i64::MAX);
        let expiry_unix = now_unix.saturating_add(expiry_delta);
        if expiry_unix <= 0 || expiry_unix as u64 > MAX_JS_SAFE_INTEGER {
            return Err(DomainError::Internal(
                "computed expiry_unix exceeds JS safe integer bounds".to_string(),
            ));
        }

        let drop_id = DropId::new();
        let privkey_bytes = Zeroizing::new(*self.config.worker_ed25519_privkey);
        let attest_input = AttestInput {
            drop_id,
            filename: clean_filename,
            plaintext_buf: input.plaintext_buf,
            net_udt_base: input.net_udt_base,
            expiry_unix,
        };

        let (attest_res, permit_guard) = tokio::task::spawn_blocking(move || {
            let signing_key = SigningKey::from_bytes(&privkey_bytes);
            let res = attest_and_encrypt(attest_input, &signing_key);
            (res, permit_guard)
        })
        .await
        .map_err(|err| DomainError::Internal(format!("attestation worker panicked: {err}")))?;
        let attest_out = attest_res?;

        let ctx = CommitContext {
            blob_store: Arc::clone(&self.blob_store),
            drop_repo: Arc::clone(&self.drop_repo),
            fiber_gateway: Arc::clone(&self.fiber_gateway),
            preimage_vault: Arc::clone(&self.preimage_vault),
            udt_type_script: self.config.udt_type_script.clone(),
            default_invoice_expiry_secs: self.config.default_invoice_expiry_secs,
            is_demo: input.is_demo,
            now_unix,
            expiry_unix,
        };

        tokio::spawn(async move {
            let _permit_guard = permit_guard;
            commit_drop_or_rollback(ctx, attest_out).await
        })
        .await
        .map_err(|err| DomainError::Internal(format!("drop commit task failed: {err}")))?
    }
}

struct CommitContext {
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    fiber_gateway: Arc<dyn FiberGateway>,
    preimage_vault: Arc<dyn PreimageVault>,
    udt_type_script: UdtTypeScript,
    default_invoice_expiry_secs: u64,
    is_demo: bool,
    now_unix: i64,
    expiry_unix: i64,
}

async fn commit_drop_or_rollback(
    ctx: CommitContext,
    attest_out: AttestOutput,
) -> Result<CreateDropOutput, DomainError> {
    let elapsed_secs =
        u64::try_from(current_unix_secs().saturating_sub(ctx.now_unix).max(0)).unwrap_or(0);
    let effective_expiry_secs = ctx.default_invoice_expiry_secs.saturating_sub(elapsed_secs).max(1);

    // Issue Seller Hold Invoice first so RPC failure leaves zero blobs, vault entries, or DB rows.
    let invoice_fut = ctx
        .fiber_gateway
        .seller_new_hold_invoice(HoldInvoiceParams {
            amount_udt_base: attest_out.pricing.net_udt_base,
            payment_hash_hex: attest_out.manifest.payment_hash.clone(),
            description: format!("KagiDrop #{}", attest_out.drop_id.as_str()),
            expiry_secs: effective_expiry_secs,
            final_expiry_delta_ms: DEFAULT_FINAL_EXPIRY_DELTA_MS,
            udt_type_script: ctx.udt_type_script,
        });
    let hold_invoice_created = if ctx.is_demo {
        tokio::time::timeout(DEMO_NEW_INVOICE_TIMEOUT, invoice_fut)
            .await
            .map_err(|_| {
                DomainError::UpstreamRpc("demo seller_new_hold_invoice timed out".to_string())
            })??
    } else {
        invoice_fut.await?
    };

    let ct_ref = match ctx
        .blob_store
        .put_ciphertext(&attest_out.drop_id, attest_out.ciphertext_blob)
        .await
    {
        Ok(blob_ref) => blob_ref,
        Err(err) => {
            compensate_failed_commit(
                &ctx.blob_store,
                &ctx.fiber_gateway,
                &ctx.preimage_vault,
                &attest_out.drop_id,
                &attest_out.manifest.payment_hash,
                false,
                true,
            )
            .await;
            return Err(err);
        }
    };

    let preview_ref = match ctx
        .blob_store
        .put_preview(
            &attest_out.drop_id,
            attest_out.preview_bytes,
            &attest_out.preview_content_type,
        )
        .await
    {
        Ok(blob_ref) => blob_ref,
        Err(err) => {
            compensate_failed_commit(
                &ctx.blob_store,
                &ctx.fiber_gateway,
                &ctx.preimage_vault,
                &attest_out.drop_id,
                &attest_out.manifest.payment_hash,
                false,
                true,
            )
            .await;
            return Err(err);
        }
    };

    let record = DropRecord {
        drop_id: attest_out.drop_id.clone(),
        is_demo: ctx.is_demo,
        status: DropStatus::Pending,
        payment_hash: attest_out.manifest.payment_hash.clone(),
        hold_invoice: hold_invoice_created.hold_invoice.clone(),
        seller_token_hash: attest_out.seller_token_hash_hex,
        net_udt_base: attest_out.pricing.net_udt_base.to_string(),
        fee_base: attest_out.pricing.fee_base.to_string(),
        buyer_total_base: attest_out.pricing.buyer_total_base.to_string(),
        manifest_json: attest_out.manifest_json,
        preview_object_key: preview_ref.object_key,
        preview_content_type: preview_ref.content_type,
        ciphertext_object_key: ct_ref.object_key,
        settled_preimage_hex: None,
        expiry_unix: ctx.expiry_unix,
        created_at: ctx.now_unix,
        updated_at: ctx.now_unix,
    };

    ctx.preimage_vault
        .insert(&attest_out.drop_id, attest_out.preimage_k)
        .await;

    if let Err(err) = ctx.drop_repo.insert_drop(&record).await {
        compensate_failed_commit(
            &ctx.blob_store,
            &ctx.fiber_gateway,
            &ctx.preimage_vault,
            &attest_out.drop_id,
            &attest_out.manifest.payment_hash,
            true,
            true,
        )
        .await;
        return Err(err);
    }

    Ok(CreateDropOutput {
        drop_id: attest_out.drop_id,
        hold_invoice: hold_invoice_created.hold_invoice,
        seller_token: attest_out.seller_token,
        salt_b64url: attest_out.salt_b64url,
        expires_at: ctx.expiry_unix,
        manifest: attest_out.manifest,
    })
}

async fn compensate_failed_commit(
    blob_store: &Arc<dyn BlobStore>,
    fiber_gateway: &Arc<dyn FiberGateway>,
    preimage_vault: &Arc<dyn PreimageVault>,
    drop_id: &DropId,
    payment_hash_hex: &str,
    remove_vault: bool,
    delete_blobs: bool,
) {
    if remove_vault {
        preimage_vault.remove(drop_id).await;
    }
    if delete_blobs && let Err(err) = blob_store.delete_drop_blobs(drop_id).await {
        let detail = redact_sensitive_text(&err.to_string());
        tracing::warn!(
            drop_id = %drop_id,
            error = %detail,
            "rollback failed to delete orphaned drop blobs"
        );
    }
    if let Err(err) = fiber_gateway.seller_cancel_invoice(payment_hash_hex).await {
        let detail = redact_sensitive_text(&err.to_string());
        tracing::warn!(
            drop_id = %drop_id,
            error = %detail,
            "rollback failed to cancel Seller Hold Invoice"
        );
    }
}
