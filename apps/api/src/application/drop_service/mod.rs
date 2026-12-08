//! Upload orchestration, public metadata loading, and Mode B `demo-pay` service
//! (`FR-1`..`FR-4`, `FR-6`, `FR-10`, `AD-4`..`AD-7`, `P1-020`).

mod create;
mod demo_pay;
mod demo_timeout;
mod lifecycle;
mod recovery;

pub use create::{DemoPermitGuard, InteractivePriorityGuard};
pub use demo_timeout::DemoTimeoutOutcome;
pub use lifecycle::ReissueDropOutput;
pub use recovery::{StartupRecoveryReport, run_startup_recovery};

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::{Mutex, Notify, RwLock, Semaphore};
use zeroize::Zeroizing;

use crate::application::config::AppConfig;
use crate::application::demo_registry::{DemoDropDto, DemoDropRegistry, DemoSlot};
use crate::application::state_coordinator::{
    DropStateCoordinator, DropStatusEvent, current_unix_secs, is_ttl_expired,
};
use crate::domain::error::DomainError;
use crate::domain::models::{AttestationManifest, DropId, DropStatus};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};

pub const DEFAULT_INTERACTIVE_DEMO_YIELD: Duration = Duration::from_secs(5);
const WORKER_BUSY_RETRY_AFTER_SECS: u64 = 5;
const DEMO_PAY_MAX_FEE_OVERHEAD_BASE: u64 = 1_000;
const DEMO_PAY_INFLIGHT_PRUNE_THRESHOLD: usize = 64;
const DEMO_PAY_PRUNE_COOLDOWN: Duration = Duration::from_secs(5);
const DEMO_PAY_GET_PAYMENT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_DEMO_TIMEOUT_HOLD_DURATION: Duration = Duration::from_millis(1_500);
const DEFAULT_DEMO_TIMEOUT_OVERALL_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DemoInflightKind {
    DemoPay,
    DemoTimeout,
}

pub(super) struct DemoPayInflightEntry {
    seq: u64,
    kind: DemoInflightKind,
}

#[derive(Default)]
pub(super) struct DemoPayInflightMap {
    entries: HashMap<(DropId, i64), DemoPayInflightEntry>,
    next_seq: u64,
    last_prune: Option<Instant>,
}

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

#[derive(Default)]
pub(super) struct AttestationPriorityState {
    pub active_interactive_uploads: AtomicUsize,
    pub demo_attestation_active: AtomicBool,
    pub demo_released_notify: Notify,
    pub acquire_gate: std::sync::Mutex<()>,
}

/// Application service orchestrating zero-retention drop creation under a 1-slot semaphore.
pub struct DropService {
    pub(super) config: Arc<AppConfig>,
    pub(super) blob_store: Arc<dyn BlobStore>,
    pub(super) drop_repo: Arc<dyn DropRepository>,
    pub(super) fiber_gateway: Arc<dyn FiberGateway>,
    pub(super) preimage_vault: Arc<dyn PreimageVault>,
    pub(super) state_coordinator: Arc<DropStateCoordinator>,
    pub(super) attestation_semaphore: Arc<Semaphore>,
    pub(super) attestation_priority: Arc<AttestationPriorityState>,
    pub(super) rebalance_lock: Arc<RwLock<()>>,
    pub(super) demo_pay_inflight: Arc<Mutex<DemoPayInflightMap>>,
    pub(super) demo_timeout_hold_duration: Duration,
    pub(super) demo_timeout_overall_deadline: Duration,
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
            attestation_priority: Arc::new(AttestationPriorityState::default()),
            rebalance_lock: Arc::new(RwLock::new(())),
            demo_pay_inflight: Arc::new(Mutex::new(DemoPayInflightMap::default())),
            demo_timeout_hold_duration: DEFAULT_DEMO_TIMEOUT_HOLD_DURATION,
            demo_timeout_overall_deadline: DEFAULT_DEMO_TIMEOUT_OVERALL_DEADLINE,
        }
    }

    /// Returns the volatile [`DemoDropRegistry`] shared via [`DropStateCoordinator`].
    #[must_use]
    pub fn demo_registry(&self) -> &Arc<DemoDropRegistry> {
        self.state_coordinator.demo_registry()
    }

    /// Overrides the `Held` pause duration for `POST /api/drops/{id}/demo-timeout`
    /// (primarily for deterministic tests).
    #[must_use]
    pub fn with_demo_timeout_hold_duration(mut self, duration: Duration) -> Self {
        self.demo_timeout_hold_duration = duration;
        self
    }

    /// Overrides the bounded overall simulation deadline for `POST /api/drops/{id}/demo-timeout`
    /// (clamped to `>= 10ms`, primarily for deterministic deadline/cleanup tests).
    #[must_use]
    pub fn with_demo_timeout_overall_deadline(mut self, deadline: Duration) -> Self {
        self.demo_timeout_overall_deadline = deadline.max(Duration::from_millis(10));
        self
    }

    /// Attaches a shared `rebalance_lock` so `demo-pay` acquires `.read().await`
    /// while circular auto-rebalance acquires `.write().await` (`AD-9`, `P1-020`).
    #[must_use]
    pub fn with_rebalance_lock(mut self, rebalance_lock: Arc<RwLock<()>>) -> Self {
        self.rebalance_lock = rebalance_lock;
        self
    }

    /// Returns the shared `rebalance_lock` wired into this service.
    #[must_use]
    pub fn rebalance_lock(&self) -> &Arc<RwLock<()>> {
        &self.rebalance_lock
    }

    /// Returns the shared [`DropStateCoordinator`] wired into this service.
    #[must_use]
    pub fn state_coordinator(&self) -> &Arc<DropStateCoordinator> {
        &self.state_coordinator
    }

    /// Returns the [`FiberGateway`] wired into this service.
    #[must_use]
    pub fn fiber_gateway(&self) -> &Arc<dyn FiberGateway> {
        &self.fiber_gateway
    }

    /// Returns the [`DropRepository`] wired into this service.
    #[must_use]
    pub fn drop_repo(&self) -> &Arc<dyn DropRepository> {
        &self.drop_repo
    }

    /// Best-effort rollback of a newly created demo drop when post-create registration aborts.
    pub(crate) async fn rollback_orphan_demo_drop_locked(
        &self,
        lifecycle_lock: &tokio::sync::OwnedMutexGuard<()>,
        drop_id: &DropId,
        payment_hash: &str,
    ) {
        self.preimage_vault.remove(drop_id).await;
        let _ = self.blob_store.delete_drop_blobs(drop_id).await;
        let _ = self.fiber_gateway.seller_cancel_invoice(payment_hash).await;
        if let Ok(Some(rec)) = self.drop_repo.get_drop(drop_id).await
            && rec.status == DropStatus::Pending
        {
            let _ = self
                .state_coordinator
                .commit_transition_locked(
                    lifecycle_lock,
                    crate::application::state_coordinator::StateTransitionRequest {
                        drop_id: drop_id.clone(),
                        expected_from: vec![DropStatus::Pending],
                        new_status: DropStatus::Cancelled,
                        settled_preimage_hex: None,
                        counter_delta: crate::domain::ports::CounterDelta::None,
                        updated_at: crate::application::state_coordinator::current_unix_secs(),
                    },
                )
                .await;
        }
    }

    /// Returns active, non-expired `Pending` `is_demo = true` drops ordered deterministically
    /// (`HdImage` then `ZipArchive`), pruning stale volatile RAM entries automatically.
    pub async fn list_demo_drops(&self) -> Result<Vec<DemoDropDto>, DomainError> {
        self.list_demo_drops_at(current_unix_secs()).await
    }

    /// Lists and reconciles active demo drops against SQLite, safety margin & TTL bounds at `now_unix`.
    pub async fn list_demo_drops_at(&self, now_unix: i64) -> Result<Vec<DemoDropDto>, DomainError> {
        let entries = self.demo_registry().snapshot_entries().await;
        if entries.is_empty() {
            return Ok(Vec::new());
        }

        let margin_secs =
            i64::try_from(self.config.settle_safety_margin_secs).unwrap_or(i64::MAX);
        let safe_cutoff = now_unix.saturating_add(margin_secs);

        let mut active = Vec::with_capacity(entries.len());
        let mut stale: Vec<(DemoSlot, DropId)> = Vec::new();

        for entry in entries {
            if safe_cutoff >= entry.expires_at
                || is_ttl_expired(entry.created_at, self.config.blob_ttl_secs, now_unix)
            {
                stale.push((entry.slot, entry.drop_id));
                continue;
            }

            let Some(record) = self.drop_repo.get_drop(&entry.drop_id).await? else {
                stale.push((entry.slot, entry.drop_id));
                continue;
            };

            if !record.is_demo
                || record.status != DropStatus::Pending
                || safe_cutoff >= record.expiry_unix
                || is_ttl_expired(record.created_at, self.config.blob_ttl_secs, now_unix)
            {
                stale.push((entry.slot, entry.drop_id));
                continue;
            }

            active.push(DemoDropDto {
                drop_id: record.drop_id,
                filename: entry.filename,
                file_type: entry.file_type,
                plaintext_size_bytes: entry.plaintext_size_bytes,
                net_udt_base: record.net_udt_base,
                fee_base: record.fee_base,
                buyer_total_base: record.buyer_total_base,
                salt_b64url: entry.salt_b64url,
                status: record.status,
            });
        }

        if !stale.is_empty() {
            self.demo_registry()
                .prune_stale_entries(|entry| {
                    stale
                        .iter()
                        .any(|(slot, id)| *slot == entry.slot && id == &entry.drop_id)
                })
                .await;
            self.state_coordinator.notify_lifecycle_changed();
        }

        Ok(active)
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
}
