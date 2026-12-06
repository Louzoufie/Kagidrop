//! Upload orchestration service coordinating RAM attestation, Hold Invoice issuance,
//! blob persistence, volatile `PreimageVault`, and SQLite commit (`FR-1`..`FR-4`, `AD-4`..`AD-6`).

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::SigningKey;
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::{
    AppConfig, DEFAULT_FINAL_EXPIRY_DELTA_MS, MAX_JS_SAFE_INTEGER,
};
use crate::application::state_coordinator::{
    DropStateCoordinator, DropStatusEvent, is_ttl_expired,
};
use crate::domain::attest::{
    AttestInput, AttestOutput, attest_and_encrypt, validate_and_clean_filename,
};
use crate::domain::error::DomainError;
use crate::domain::models::{
    AttestationManifest, DropId, DropRecord, DropStatus, HoldInvoiceParams, UdtTypeScript,
};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use crate::domain::pricing::calculate_pricing;

const WORKER_BUSY_RETRY_AFTER_SECS: u64 = 5;

/// Input payload passed to [`DropService::create_drop_with_permit`].
pub struct CreateDropInput {
    pub filename: String,
    pub plaintext_buf: Zeroizing<Vec<u8>>,
    pub net_udt_base: u64,
    pub is_demo: bool,
}

impl fmt::Debug for CreateDropInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateDropInput")
            .field("filename", &self.filename)
            .field("plaintext_len", &self.plaintext_buf.len())
            .field("net_udt_base", &self.net_udt_base)
            .field("is_demo", &self.is_demo)
            .finish()
    }
}

/// Output returned on successful Atomic Drop creation (`HTTP 201`).
///
/// `seller_token` and `salt_b64url` are zeroized on drop and NEVER persisted server-side.
pub struct CreateDropOutput {
    pub drop_id: DropId,
    pub hold_invoice: String,
    pub seller_token: Zeroizing<String>,
    pub salt_b64url: Zeroizing<String>,
    pub expires_at: i64,
    pub manifest: AttestationManifest,
}

impl fmt::Debug for CreateDropOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateDropOutput")
            .field("drop_id", &self.drop_id)
            .field("expires_at", &self.expires_at)
            .field("seller_token", &"[REDACTED]")
            .field("salt_b64url", &"[REDACTED]")
            .finish()
    }
}

/// Public non-secret drop metadata returned by `GET /api/drops/:id` (`FR-6`, `NFR-4`).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PublicDropMetadata {
    pub drop_id: DropId,
    pub status: DropStatus,
    pub is_demo: bool,
    pub hold_invoice: String,
    pub preview_url: String,
    pub ciphertext_url: String,
    pub net_udt_base: String,
    pub fee_base: String,
    pub buyer_total_base: String,
    pub expires_at: i64,
    pub can_reissue: bool,
    pub settled_preimage_hex: Option<String>,
    pub manifest: AttestationManifest,
}

impl fmt::Debug for PublicDropMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublicDropMetadata")
            .field("drop_id", &self.drop_id)
            .field("status", &self.status)
            .field("is_demo", &self.is_demo)
            .field("expires_at", &self.expires_at)
            .field("can_reissue", &self.can_reissue)
            .field(
                "settled_preimage_hex",
                &self.settled_preimage_hex.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Application service orchestrating zero-retention drop creation under a 1-slot semaphore.
pub struct DropService {
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    fiber_gateway: Arc<dyn FiberGateway>,
    preimage_vault: Arc<dyn PreimageVault>,
    state_coordinator: Arc<DropStateCoordinator>,
    attestation_semaphore: Arc<Semaphore>,
}

impl DropService {
    /// Creates a new [`DropService`] enforcing max `1` concurrent heavy RAM attestation job.
    #[must_use]
    pub fn new(
        config: Arc<AppConfig>,
        blob_store: Arc<dyn BlobStore>,
        drop_repo: Arc<dyn DropRepository>,
        fiber_gateway: Arc<dyn FiberGateway>,
        preimage_vault: Arc<dyn PreimageVault>,
    ) -> Self {
        let state_coordinator = Arc::new(DropStateCoordinator::new(
            Arc::clone(&drop_repo),
            Arc::clone(&preimage_vault),
            config.can_reissue_enabled,
        ));
        Self::new_with_coordinator(
            config,
            blob_store,
            drop_repo,
            fiber_gateway,
            preimage_vault,
            state_coordinator,
        )
    }

    /// Creates a [`DropService`] sharing an externally managed [`DropStateCoordinator`].
    #[must_use]
    pub fn new_with_coordinator(
        config: Arc<AppConfig>,
        blob_store: Arc<dyn BlobStore>,
        drop_repo: Arc<dyn DropRepository>,
        fiber_gateway: Arc<dyn FiberGateway>,
        preimage_vault: Arc<dyn PreimageVault>,
        state_coordinator: Arc<DropStateCoordinator>,
    ) -> Self {
        Self {
            config,
            blob_store,
            drop_repo,
            fiber_gateway,
            preimage_vault,
            state_coordinator,
            attestation_semaphore: Arc::new(Semaphore::new(1)),
        }
    }

    /// Returns the shared [`DropStateCoordinator`] wired into this service.
    #[must_use]
    pub fn state_coordinator(&self) -> &Arc<DropStateCoordinator> {
        &self.state_coordinator
    }

    /// Loads public non-secret drop metadata using the current system Unix timestamp.
    pub async fn get_public_drop(&self, raw_id: &str) -> Result<PublicDropMetadata, DomainError> {
        self.get_public_drop_at(raw_id, current_unix_secs()).await
    }

    /// Loads public non-secret drop metadata enforcing TTL boundary against `now_unix`.
    pub async fn get_public_drop_at(
        &self,
        raw_id: &str,
        now_unix: i64,
    ) -> Result<PublicDropMetadata, DomainError> {
        let drop_id = DropId::parse(raw_id)
            .map_err(|_| DomainError::NotFound("Requested drop was not found".to_string()))?;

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

        let manifest: AttestationManifest =
            serde_json::from_str(&record.manifest_json).map_err(|err| {
                DomainError::Internal(format!(
                    "corrupt attestation manifest JSON for {}: {err}",
                    record.drop_id
                ))
            })?;

        let preview_url = self
            .blob_store
            .public_preview_url(&record.drop_id, &record.preview_object_key);
        let ciphertext_url = self
            .blob_store
            .public_ciphertext_url(&record.drop_id, &record.ciphertext_object_key);

        let settled_preimage_hex = DropStatusEvent::from_record(&record)?.preimage_hex;

        let can_reissue = if self.config.can_reissue_enabled
            && !matches!(record.status, DropStatus::Settled | DropStatus::Cancelled)
        {
            self.preimage_vault.get(&record.drop_id).await.is_some()
        } else {
            false
        };

        Ok(PublicDropMetadata {
            drop_id: record.drop_id,
            status: record.status,
            is_demo: record.is_demo,
            hold_invoice: record.hold_invoice,
            preview_url,
            ciphertext_url,
            net_udt_base: record.net_udt_base,
            fee_base: record.fee_base,
            buyer_total_base: record.buyer_total_base,
            expires_at: record.expiry_unix,
            can_reissue,
            settled_preimage_hex,
            manifest,
        })
    }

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

        let (attest_res, permit) = tokio::task::spawn_blocking(move || {
            let signing_key = SigningKey::from_bytes(&privkey_bytes);
            let res = attest_and_encrypt(attest_input, &signing_key);
            (res, permit)
        })
        .await
        .map_err(|err| DomainError::Internal(format!("attestation worker panicked: {err}")))?;
        let attest_out = attest_res?;

        let blob_store = Arc::clone(&self.blob_store);
        let drop_repo = Arc::clone(&self.drop_repo);
        let fiber_gateway = Arc::clone(&self.fiber_gateway);
        let preimage_vault = Arc::clone(&self.preimage_vault);
        let udt_type_script = self.config.udt_type_script.clone();
        let default_invoice_expiry_secs = self.config.default_invoice_expiry_secs;
        let is_demo = input.is_demo;

        let ctx = CommitContext {
            blob_store,
            drop_repo,
            fiber_gateway,
            preimage_vault,
            udt_type_script,
            default_invoice_expiry_secs,
            is_demo,
            now_unix,
            expiry_unix,
        };

        tokio::spawn(async move {
            let _permit = permit;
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
    let hold_invoice_created = ctx
        .fiber_gateway
        .seller_new_hold_invoice(HoldInvoiceParams {
            amount_udt_base: attest_out.pricing.net_udt_base,
            payment_hash_hex: attest_out.manifest.payment_hash.clone(),
            description: format!("KagiDrop #{}", attest_out.drop_id.as_str()),
            expiry_secs: effective_expiry_secs,
            final_expiry_delta_ms: DEFAULT_FINAL_EXPIRY_DELTA_MS,
            udt_type_script: ctx.udt_type_script,
        })
        .await?;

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

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
