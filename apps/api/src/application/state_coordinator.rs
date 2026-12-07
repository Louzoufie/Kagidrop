//! Single-writer Compare-And-Swap drop lifecycle coordinator (`AD-6`, `AD-7`, `FR-9`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard, broadcast};
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::demo_registry::DemoDropRegistry;
use crate::domain::crypto::sha256_hex;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropRecord, DropStatus};
use crate::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};

pub const DEFAULT_SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const BROADCAST_CHANNEL_CAPACITY: usize = 32;
const PRUNE_THRESHOLD: usize = 64;

/// Returns the current system Unix timestamp in seconds (`0` if clock precedes `UNIX_EPOCH`).
#[must_use]
pub fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Returns `true` when `now_unix >= created_at + blob_ttl_secs` (`BLK-2`, `AD-10`).
#[must_use]
pub fn is_ttl_expired(created_at: i64, blob_ttl_secs: u64, now_unix: i64) -> bool {
    let ttl_secs = i64::try_from(blob_ttl_secs).unwrap_or(i64::MAX);
    now_unix >= created_at.saturating_add(ttl_secs)
}

/// Validates and normalizes a `64`-char hex `settled_preimage_hex`.
pub fn normalize_preimage_hex(raw_hex: &str) -> Result<String, DomainError> {
    if raw_hex.len() != 64 || !raw_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DomainError::Internal(
            "Settled drop requires 64-char hex settled_preimage_hex".to_string(),
        ));
    }
    Ok(raw_hex.to_ascii_lowercase())
}

/// Outcome of probing `Buyer fnn` `get_payment` for a `Paid` Hold Invoice preimage.
pub enum BuyerPreimageProbe {
    Recovered(Zeroizing<String>),
    TransportOrTimeout(String),
    Unrecoverable(String),
}

/// Parses a drop's persisted `fee_base` integer or returns [`DomainError::Internal`].
pub fn parse_fee_base(drop_id: &DropId, raw_fee_base: &str) -> Result<u64, DomainError> {
    raw_fee_base
        .parse::<u64>()
        .map_err(|err| DomainError::Internal(format!("corrupt fee_base for {drop_id}: {err}")))
}

/// Returns `true` when an upstream Fiber lookup error indicates no payment record exists yet.
#[must_use]
pub fn is_payment_not_found_error(err: &DomainError) -> bool {
    matches!(err, DomainError::NotFound(_))
        || err.to_string().to_ascii_lowercase().contains("not found")
}

/// Returns `true` when an upstream Fiber error reflects a transient transport/connect/HTTP-5xx
/// failure where bounded readiness retry is appropriate.
#[must_use]
pub fn is_transient_fiber_transport_error(err: &DomainError) -> bool {
    match err {
        DomainError::UpstreamRpc(msg) => {
            msg.contains("transport error:")
                || msg.contains("HTTP 429")
                || msg.contains("HTTP 500")
                || msg.contains("HTTP 502")
                || msg.contains("HTTP 503")
                || msg.contains("HTTP 504")
        }
        _ => false,
    }
}

/// Recovers a verified `64`-char lowercase hex preimage `K` from `PreimageVault` (when present)
/// or falls back to `Buyer fnn` `get_payment` within `timeout`.
pub async fn recover_settled_preimage_with_vault(
    preimage_vault: Option<&Arc<dyn PreimageVault>>,
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    timeout: Duration,
) -> Result<Zeroizing<String>, DomainError> {
    if let Some(vault) = preimage_vault
        && let Some(k) = vault.get(drop_id).await
    {
        if sha256_hex(&*k) != payment_hash {
            tracing::error!(
                drop_id = %drop_id,
                "PreimageVault entry SHA-256 digest does not match drop payment_hash"
            );
            return Err(DomainError::Internal(format!(
                "PreimageVault digest mismatch for {drop_id}"
            )));
        }
        return Ok(Zeroizing::new(hex::encode(*k)));
    }

    recover_preimage_from_buyer_payment(fiber_gateway, drop_id, payment_hash, timeout).await
}

/// Queries `Buyer fnn` `get_payment` within `timeout`, classifying recovered preimages vs.
/// transient transport/timeout errors vs. unrecoverable missing/mismatched preimages.
pub async fn probe_preimage_from_buyer_payment(
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    timeout: Duration,
) -> BuyerPreimageProbe {
    let payment = match tokio::time::timeout(timeout, fiber_gateway.buyer_get_payment(payment_hash))
        .await
    {
        Ok(Ok(payment)) => payment,
        Ok(Err(err)) => {
            let safe_detail = redact_sensitive_text(&err.to_string());
            let msg = format!(
                "Paid invoice recovery failed to query buyer get_payment for {drop_id}: {safe_detail}"
            );
            return if is_transient_fiber_transport_error(&err) {
                BuyerPreimageProbe::TransportOrTimeout(msg)
            } else {
                BuyerPreimageProbe::Unrecoverable(msg)
            };
        }
        Err(_) => {
            return BuyerPreimageProbe::TransportOrTimeout(format!(
                "Paid invoice recovery timed out querying buyer get_payment for {drop_id}"
            ));
        }
    };

    let Some(raw_hex) = payment.payment_preimage_hex.as_deref() else {
        return BuyerPreimageProbe::Unrecoverable(format!(
            "Paid invoice recovery missing preimage in both PreimageVault and buyer get_payment for {drop_id}"
        ));
    };
    let trimmed = raw_hex
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw_hex.trim().strip_prefix("0X"))
        .unwrap_or_else(|| raw_hex.trim());
    let normalized = match normalize_preimage_hex(trimmed) {
        Ok(val) => Zeroizing::new(val),
        Err(err) => return BuyerPreimageProbe::Unrecoverable(err.to_string()),
    };
    let decoded = match hex::decode(&*normalized) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(err) => {
            return BuyerPreimageProbe::Unrecoverable(format!(
                "Paid invoice recovery received non-hex preimage for {drop_id}: {err}"
            ));
        }
    };
    if sha256_hex(&decoded) != payment_hash {
        tracing::error!(
            drop_id = %drop_id,
            "Recovered buyer get_payment preimage SHA-256 digest does not match payment_hash"
        );
        return BuyerPreimageProbe::Unrecoverable(format!(
            "Paid invoice recovery preimage SHA-256 mismatch for {drop_id}"
        ));
    }
    BuyerPreimageProbe::Recovered(normalized)
}

/// Queries `Buyer fnn` `get_payment` within `timeout` to recover and verify a `64`-char
/// lowercase hex preimage `K` whose `SHA-256` digest matches `payment_hash`.
pub async fn recover_preimage_from_buyer_payment(
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_id: &DropId,
    payment_hash: &str,
    timeout: Duration,
) -> Result<Zeroizing<String>, DomainError> {
    match probe_preimage_from_buyer_payment(fiber_gateway, drop_id, payment_hash, timeout).await {
        BuyerPreimageProbe::Recovered(hex) => Ok(hex),
        BuyerPreimageProbe::TransportOrTimeout(msg) | BuyerPreimageProbe::Unrecoverable(msg) => {
            Err(DomainError::Internal(msg))
        }
    }
}

/// Broadcast payload emitted on every committed drop status transition (`AD-7`, `FR-9`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropStatusEvent {
    pub status: DropStatus,
    pub preimage_hex: Option<String>,
}

impl DropStatusEvent {
    /// Builds a validated [`DropStatusEvent`] from a persisted [`DropRecord`].
    ///
    /// Strictly gates `preimage_hex` on `DropStatus::Settled` and rejects corrupt `Settled`
    /// records that are missing or carry malformed `settled_preimage_hex`.
    pub fn from_record(record: &DropRecord) -> Result<Self, DomainError> {
        let preimage_hex = if record.status == DropStatus::Settled {
            let raw = record.settled_preimage_hex.as_deref().ok_or_else(|| {
                DomainError::Internal(format!(
                    "Settled drop {} is missing settled_preimage_hex",
                    record.drop_id
                ))
            })?;
            Some(normalize_preimage_hex(raw)?)
        } else {
            None
        };
        Ok(Self {
            status: record.status,
            preimage_hex,
        })
    }
}

impl fmt::Debug for DropStatusEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropStatusEvent")
            .field("status", &self.status)
            .field(
                "preimage_hex",
                &self.preimage_hex.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Request describing an atomic drop lifecycle CAS transition.
#[derive(Clone)]
pub struct StateTransitionRequest {
    pub drop_id: DropId,
    pub expected_from: Vec<DropStatus>,
    pub new_status: DropStatus,
    pub settled_preimage_hex: Option<String>,
    pub counter_delta: CounterDelta,
    pub updated_at: i64,
}

impl fmt::Debug for StateTransitionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateTransitionRequest")
            .field("drop_id", &self.drop_id)
            .field("expected_from", &self.expected_from)
            .field("new_status", &self.new_status)
            .field(
                "settled_preimage_hex",
                &self.settled_preimage_hex.as_ref().map(|_| "[REDACTED]"),
            )
            .field("counter_delta", &self.counter_delta)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

struct ChannelEntry {
    tx: broadcast::Sender<DropStatusEvent>,
    seq_tx: broadcast::Sender<(u64, DropStatusEvent)>,
    latest_seq: u64,
}

impl ChannelEntry {
    fn new() -> Self {
        Self {
            tx: broadcast::channel(BROADCAST_CHANNEL_CAPACITY).0,
            seq_tx: broadcast::channel(BROADCAST_CHANNEL_CAPACITY).0,
            latest_seq: 0,
        }
    }

    fn has_receivers(&self) -> bool {
        self.tx.receiver_count() > 0 || self.seq_tx.receiver_count() > 0
    }
}

/// Single choke point owning per-drop `lifecycle_lock`s, SQLite CAS transitions,
/// `PreimageVault` cleanup, and `tokio::sync::broadcast` SSE fan-out.
pub struct DropStateCoordinator {
    drop_repo: Arc<dyn DropRepository>,
    preimage_vault: Arc<dyn PreimageVault>,
    can_reissue_enabled: bool,
    sse_heartbeat_interval: Duration,
    lifecycle_locks: Mutex<HashMap<DropId, Weak<Mutex<()>>>>,
    channels: Mutex<HashMap<DropId, ChannelEntry>>,
    transition_notify: Arc<Notify>,
    demo_registry: Arc<DemoDropRegistry>,
}

impl DropStateCoordinator {
    /// Creates a new [`DropStateCoordinator`] with the default `15s` SSE heartbeat interval.
    #[must_use]
    pub fn new(
        drop_repo: Arc<dyn DropRepository>,
        preimage_vault: Arc<dyn PreimageVault>,
        can_reissue_enabled: bool,
    ) -> Self {
        Self {
            drop_repo,
            preimage_vault,
            can_reissue_enabled,
            sse_heartbeat_interval: DEFAULT_SSE_HEARTBEAT_INTERVAL,
            lifecycle_locks: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            transition_notify: Arc::new(Notify::new()),
            demo_registry: Arc::new(DemoDropRegistry::new()),
        }
    }

    /// Attaches a shared [`DemoDropRegistry`] so non-`Pending` CAS transitions prune `#s` immediately.
    #[must_use]
    pub fn with_demo_registry(mut self, registry: Arc<DemoDropRegistry>) -> Self {
        self.demo_registry = registry;
        self
    }

    /// Returns the [`DemoDropRegistry`] bound to this coordinator.
    #[must_use]
    pub fn demo_registry(&self) -> &Arc<DemoDropRegistry> {
        &self.demo_registry
    }

    /// Returns the lifecycle change [`Notify`] woken after committed transitions or TTL purges.
    #[must_use]
    pub fn transition_notifier(&self) -> &Arc<Notify> {
        &self.transition_notify
    }

    /// Wakes background workers (e.g. [`crate::workers::demo_bootstrapper::DemoBootstrapper`])
    /// waiting on drop lifecycle or TTL changes.
    pub fn notify_lifecycle_changed(&self) {
        self.transition_notify.notify_waiters();
    }

    /// Overrides the SSE heartbeat interval (clamped to `>= 1ms`, useful for deterministic tests).
    #[must_use]
    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.sse_heartbeat_interval = interval.max(Duration::from_millis(1));
        self
    }

    /// Returns the configured SSE heartbeat emission interval.
    #[must_use]
    pub fn sse_heartbeat_interval(&self) -> Duration {
        self.sse_heartbeat_interval
    }

    /// Returns the number of live per-drop lock entries currently tracked (primarily for tests).
    pub async fn active_lock_count(&self) -> usize {
        let mut guard = self.lifecycle_locks.lock().await;
        guard.retain(|_, weak| weak.strong_count() > 0);
        guard.len()
    }

    /// Returns the number of active SSE broadcast channels currently tracked (primarily for tests).
    pub async fn active_channel_count(&self) -> usize {
        let mut guard = self.channels.lock().await;
        guard.retain(|_, entry| entry.has_receivers());
        guard.len()
    }

    async fn get_or_create_lock(&self, drop_id: &DropId) -> Arc<Mutex<()>> {
        let mut guard = self.lifecycle_locks.lock().await;
        if let Some(existing) = guard.get(drop_id).and_then(Weak::upgrade) {
            return existing;
        }
        if guard.len() >= PRUNE_THRESHOLD {
            guard.retain(|_, weak| weak.strong_count() > 0);
        }
        let created = Arc::new(Mutex::new(()));
        guard.insert(drop_id.clone(), Arc::downgrade(&created));
        created
    }

    /// Acquires the exclusive per-drop `lifecycle_lock`, awaiting if another worker holds it.
    pub async fn acquire_lifecycle_lock(&self, drop_id: &DropId) -> OwnedMutexGuard<()> {
        self.get_or_create_lock(drop_id).await.lock_owned().await
    }

    /// Attempts non-blocking acquisition of the per-drop `lifecycle_lock` (`409` single-flight guard).
    pub async fn try_acquire_lifecycle_lock(
        &self,
        drop_id: &DropId,
    ) -> Result<OwnedMutexGuard<()>, DomainError> {
        self.get_or_create_lock(drop_id)
            .await
            .try_lock_owned()
            .map_err(|_| {
                DomainError::Conflict(format!(
                    "drop {drop_id} already has a lifecycle transition in flight"
                ))
            })
    }

    /// Commits a SQLite CAS transition under a caller-held per-drop `lifecycle_lock`.
    ///
    /// Mutates `PreimageVault` (`AD-6`) and broadcasts [`DropStatusEvent`] **if and only if**
    /// `DropRepository::cas_transition` reports `Ok(true)` (`rows_affected == 1`).
    pub async fn commit_transition_locked(
        &self,
        _lock: &OwnedMutexGuard<()>,
        req: StateTransitionRequest,
    ) -> Result<bool, DomainError> {
        if req.expected_from.is_empty() {
            return Err(DomainError::Internal(
                "CAS transition requires at least one expected_from status".to_string(),
            ));
        }
        if req
            .expected_from
            .iter()
            .any(|s| matches!(s, DropStatus::Settled | DropStatus::Cancelled))
        {
            return Err(DomainError::Internal(
                "cannot transition from terminal drop status (Settled/Cancelled)".to_string(),
            ));
        }
        match req.counter_delta {
            CounterDelta::None => {}
            CounterDelta::Settled { .. } => {
                if req.new_status != DropStatus::Settled {
                    return Err(DomainError::Internal(
                        "CounterDelta::Settled is only valid on Settled transitions".to_string(),
                    ));
                }
            }
            CounterDelta::AutoRefund => {
                if !matches!(req.new_status, DropStatus::Cancelled | DropStatus::Expired) {
                    return Err(DomainError::Internal(
                        "CounterDelta::AutoRefund is only valid on Cancelled/Expired transitions"
                            .to_string(),
                    ));
                }
            }
        }

        let normalized_preimage = match (req.new_status, req.settled_preimage_hex) {
            (DropStatus::Settled, Some(raw_hex)) => Some(normalize_preimage_hex(&raw_hex)?),
            (DropStatus::Settled, None) => {
                return Err(DomainError::Internal(
                    "Settled transition requires settled_preimage_hex".to_string(),
                ));
            }
            (_, Some(_)) => {
                return Err(DomainError::Internal(
                    "non-Settled transition must not provide settled_preimage_hex".to_string(),
                ));
            }
            (_, None) => None,
        };

        let transitioned = self
            .drop_repo
            .cas_transition(
                &req.drop_id,
                &req.expected_from,
                req.new_status,
                normalized_preimage.as_deref(),
                req.counter_delta,
                req.updated_at,
            )
            .await?;

        if !transitioned {
            return Ok(false);
        }

        let removed_demo = if req.new_status != DropStatus::Pending {
            self.demo_registry.remove_by_drop_id(&req.drop_id).await
        } else {
            false
        };

        match req.new_status {
            DropStatus::Settled | DropStatus::Cancelled => {
                self.preimage_vault.remove(&req.drop_id).await;
            }
            DropStatus::Expired => {
                if !self.can_reissue_enabled || removed_demo {
                    self.preimage_vault.remove(&req.drop_id).await;
                }
            }
            DropStatus::Pending | DropStatus::Held => {}
        }

        let event = DropStatusEvent {
            status: req.new_status,
            preimage_hex: if req.new_status == DropStatus::Settled {
                normalized_preimage
            } else {
                None
            },
        };
        self.publish_event(&req.drop_id, event).await;
        self.notify_lifecycle_changed();

        tracing::info!(
            drop_id = %req.drop_id,
            status = ?req.new_status,
            "committed drop lifecycle transition"
        );

        Ok(true)
    }

    /// Acquires the per-drop `lifecycle_lock` and executes [`Self::commit_transition_locked`].
    pub async fn commit_transition(&self, req: StateTransitionRequest) -> Result<bool, DomainError> {
        let lock = self.acquire_lifecycle_lock(&req.drop_id).await;
        self.commit_transition_locked(&lock, req).await
    }

    /// Commits a SQLite CAS invoice reissue (`Expired -> Pending`) under a caller-held per-drop
    /// `lifecycle_lock` and broadcasts [`DropStatusEvent`] (`Pending`) iff `rows_affected == 1` (`AD-7`).
    pub async fn commit_reissue_locked(
        &self,
        _lock: &OwnedMutexGuard<()>,
        drop_id: &DropId,
        hold_invoice: &str,
        manifest_json: &str,
        expiry_unix: i64,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        if hold_invoice.trim().is_empty() || manifest_json.trim().is_empty() || expiry_unix <= 0 {
            return Err(DomainError::Internal(
                "reissue commit requires non-empty hold_invoice, manifest_json, and positive expiry_unix"
                    .to_string(),
            ));
        }

        let reissued = self
            .drop_repo
            .update_reissued_invoice(drop_id, hold_invoice, manifest_json, expiry_unix, updated_at)
            .await?;

        if !reissued {
            return Ok(false);
        }

        // Clear any stale `withhold_settle` flag so future TLCs on the reissued invoice can settle cleanly.
        self.preimage_vault.set_withhold_settle(drop_id, false).await;

        self.publish_event(
            drop_id,
            DropStatusEvent {
                status: DropStatus::Pending,
                preimage_hex: None,
            },
        )
        .await;
        self.notify_lifecycle_changed();

        tracing::info!(
            drop_id = %drop_id,
            status = ?DropStatus::Pending,
            expiry_unix,
            "committed drop invoice reissue"
        );

        Ok(true)
    }

    /// Subscribes to live [`DropStatusEvent`] broadcasts for `drop_id` (`AD-7`).
    ///
    /// Callers MUST invoke this **before** reading the SQLite snapshot so connect-window transitions
    /// cannot be missed.
    pub async fn subscribe(&self, drop_id: &DropId) -> broadcast::Receiver<DropStatusEvent> {
        let mut guard = self.channels.lock().await;
        if let Some(entry) = guard.get(drop_id) {
            return entry.tx.subscribe();
        }
        if guard.len() >= PRUNE_THRESHOLD {
            guard.retain(|_, entry| entry.has_receivers());
        }
        guard
            .entry(drop_id.clone())
            .or_insert_with(ChannelEntry::new)
            .tx
            .subscribe()
    }

    /// Subscribes to sequenced [`DropStatusEvent`] broadcasts for `drop_id`, returning the
    /// receiver along with the latest published sequence number at subscription time.
    pub async fn subscribe_sequenced(
        &self,
        drop_id: &DropId,
    ) -> (broadcast::Receiver<(u64, DropStatusEvent)>, u64) {
        let mut guard = self.channels.lock().await;
        if let Some(entry) = guard.get(drop_id) {
            return (entry.seq_tx.subscribe(), entry.latest_seq);
        }
        if guard.len() >= PRUNE_THRESHOLD {
            guard.retain(|_, entry| entry.has_receivers());
        }
        let entry = guard
            .entry(drop_id.clone())
            .or_insert_with(ChannelEntry::new);
        (entry.seq_tx.subscribe(), entry.latest_seq)
    }

    /// Returns the latest published sequence number for `drop_id` (`0` if no active channel).
    pub async fn current_seq(&self, drop_id: &DropId) -> u64 {
        let guard = self.channels.lock().await;
        guard.get(drop_id).map_or(0, |entry| entry.latest_seq)
    }

    async fn publish_event(&self, drop_id: &DropId, event: DropStatusEvent) {
        let mut guard = self.channels.lock().await;
        if let Some(entry) = guard.get_mut(drop_id) {
            if !entry.has_receivers() {
                guard.remove(drop_id);
                return;
            }
            entry.latest_seq = entry.latest_seq.saturating_add(1);
            let seq = entry.latest_seq;
            if entry.tx.receiver_count() > 0 {
                let _ = entry.tx.send(event.clone());
            }
            if entry.seq_tx.receiver_count() > 0 {
                let _ = entry.seq_tx.send((seq, event));
            }
        }
    }
}
