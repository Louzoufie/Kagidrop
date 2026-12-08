//! Pre-seeded `2`-slot demo drop bootstrapper maintaining `<= 10s` replenishment (`FR-14`, `NFR-8`, `AD-4`, `AD-9`).

pub use super::demo_fixtures::{hd_image_fixture_bytes, zip_archive_fixture_bytes};

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use crate::application::demo_registry::{DemoDropEntry, DemoSlot};
use crate::application::drop_service::{CreateDropInput, DropService};
use crate::application::state_coordinator::{
    DropStateCoordinator, current_unix_secs, is_ttl_expired,
};
use crate::domain::error::DomainError;
use crate::domain::models::DropStatus;
use crate::domain::ports::DropRepository;
use crate::domain::pricing::calculate_pricing;

use super::demo_fixtures::demo_fixture_spec;

pub const DEFAULT_DEMO_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_BACKOFF_SCHEDULE_MS: [u64; 6] = [25, 50, 100, 250, 500, 1_000];

fn is_shutdown_signaled(rx: &watch::Receiver<bool>) -> bool {
    *rx.borrow() || rx.has_changed().is_err()
}

/// Summary of a single `DemoBootstrapper::reconcile_once` pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapReport {
    pub active_slots: usize,
    pub replenished_count: usize,
    pub yielded_or_contended: bool,
}

/// Background worker maintaining `2` active non-expired `Pending` demo Atomic Drops
/// (`1` HD PNG + `1` multi-entry ZIP) backed by volatile RAM `#s` (`Zeroizing<String>`).
#[derive(Clone)]
pub struct DemoBootstrapper {
    config: Arc<AppConfig>,
    drop_repo: Arc<dyn DropRepository>,
    drop_service: Arc<DropService>,
    state_coordinator: Arc<DropStateCoordinator>,
    reconcile_interval: Duration,
    backoff_schedule_ms: Vec<u64>,
}

impl DemoBootstrapper {
    /// Constructs a [`DemoBootstrapper`] with default `5s` periodic reconcile interval and
    /// bounded exponential backoff (`25ms..1000ms`).
    #[must_use]
    pub fn new(
        config: Arc<AppConfig>,
        drop_repo: Arc<dyn DropRepository>,
        drop_service: Arc<DropService>,
        state_coordinator: Arc<DropStateCoordinator>,
    ) -> Self {
        Self {
            config,
            drop_repo,
            drop_service,
            state_coordinator,
            reconcile_interval: DEFAULT_DEMO_RECONCILE_INTERVAL,
            backoff_schedule_ms: DEFAULT_BACKOFF_SCHEDULE_MS.to_vec(),
        }
    }

    /// Overrides the periodic reconcile tick interval (clamped to `>= 10ms`).
    #[must_use]
    pub fn with_reconcile_interval(mut self, interval: Duration) -> Self {
        self.reconcile_interval = interval.max(Duration::from_millis(10));
        self
    }

    /// Overrides the bounded backoff schedule in milliseconds (useful for deterministic tests).
    #[must_use]
    pub fn with_backoff_schedule(mut self, schedule_ms: Vec<u64>) -> Self {
        self.backoff_schedule_ms = if schedule_ms.is_empty() {
            vec![25]
        } else {
            schedule_ms
        };
        self
    }

    /// Reconciles active demo slots at `now_unix` and replenishes any missing slots, yielding
    /// priority to interactive `POST /api/drops` uploads on the 1-slot semaphore.
    pub async fn reconcile_once(&self, now_unix: i64) -> Result<BootstrapReport, DomainError> {
        self.reconcile_once_with_shutdown(now_unix, None).await
    }

    /// Reconciles active demo slots at `now_unix` while honoring an optional `shutdown` watch
    /// receiver so per-slot contention backoff aborts promptly during graceful shutdown.
    pub async fn reconcile_once_with_shutdown(
        &self,
        now_unix: i64,
        mut shutdown: Option<&mut watch::Receiver<bool>>,
    ) -> Result<BootstrapReport, DomainError> {
        let _ = self.drop_service.list_demo_drops_at(now_unix).await?;
        let occupied = self.drop_service.demo_registry().occupied_slots().await;
        let missing: Vec<DemoSlot> = DemoSlot::ALL
            .into_iter()
            .filter(|slot| !occupied.contains(slot))
            .collect();

        if missing.is_empty() {
            return Ok(BootstrapReport {
                active_slots: DemoSlot::ALL.len(),
                replenished_count: 0,
                yielded_or_contended: false,
            });
        }

        let mut replenished_count = 0usize;
        let mut yielded_or_contended = false;
        let mut first_err: Option<DomainError> = None;

        for slot in missing {
            if shutdown.as_deref().is_some_and(is_shutdown_signaled) {
                break;
            }

            let spec = demo_fixture_spec(slot);
            let payload_len = match u64::try_from(spec.bytes.len()) {
                Ok(len) => len,
                Err(_) => {
                    let err = DomainError::PayloadTooLarge(
                        "bundled demo fixture size overflows u64".to_string(),
                    );
                    tracing::warn!(
                        slot = ?slot,
                        "bundled demo fixture size overflows u64; skipping slot"
                    );
                    first_err.get_or_insert(err);
                    continue;
                }
            };
            if payload_len > self.config.max_upload_bytes {
                tracing::warn!(
                    slot = ?slot,
                    payload_len,
                    max_upload_bytes = self.config.max_upload_bytes,
                    "bundled demo fixture exceeds active MAX_UPLOAD_BYTES; skipping slot"
                );
                first_err.get_or_insert_with(|| {
                    DomainError::PayloadTooLarge(format!(
                        "bundled demo fixture '{}' ({payload_len} bytes) exceeds active MAX_UPLOAD_BYTES ({})",
                        spec.filename, self.config.max_upload_bytes
                    ))
                });
                continue;
            }

            let mut guard = self.drop_service.acquire_demo_attestation_permit();
            if guard.is_none() {
                yielded_or_contended = true;
                let mut shutdown_signaled = false;
                for &delay_ms in &self.backoff_schedule_ms {
                    if let Some(rx) = shutdown.as_deref_mut() {
                        if is_shutdown_signaled(rx) {
                            shutdown_signaled = true;
                            break;
                        }
                        tokio::select! {
                            biased;
                            changed = rx.changed() => {
                                if changed.is_err() || *rx.borrow() {
                                    shutdown_signaled = true;
                                    break;
                                }
                            }
                            () = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                        }
                    } else {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    guard = self.drop_service.acquire_demo_attestation_permit();
                    if guard.is_some() {
                        break;
                    }
                }
                if shutdown_signaled {
                    break;
                }
            }

            let Some(guard) = guard else {
                continue;
            };

            if let Err(err) = calculate_pricing(spec.net_udt_base) {
                drop(guard);
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    slot = ?slot,
                    error = %safe_err,
                    "demo slot pricing validation failed; skipping slot"
                );
                first_err.get_or_insert(err);
                continue;
            }

            let created_res = self
                .drop_service
                .create_demo_drop_with_guard(
                    guard,
                    CreateDropInput {
                        filename: spec.filename.to_string(),
                        plaintext_buf: Zeroizing::new(spec.bytes.to_vec()),
                        net_udt_base: spec.net_udt_base,
                        is_demo: true,
                    },
                )
                .await;

            let created = match created_res {
                Ok(out) => out,
                Err(err) => {
                    let safe_err = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        slot = ?slot,
                        error = %safe_err,
                        "demo slot replenishment failed; continuing remaining slots"
                    );
                    first_err.get_or_insert(err);
                    continue;
                }
            };
            drop(created.seller_token);

            let _lifecycle_lock = self
                .state_coordinator
                .acquire_lifecycle_lock(&created.drop_id)
                .await;
            let persisted = match self.drop_repo.get_drop(&created.drop_id).await {
                Ok(Some(rec)) => rec,
                Ok(None) => {
                    self.drop_service
                        .rollback_orphan_demo_drop_locked(
                            &_lifecycle_lock,
                            &created.drop_id,
                            &created.manifest.payment_hash,
                        )
                        .await;
                    continue;
                }
                Err(err) => {
                    let safe_err = redact_sensitive_text(&err.to_string());
                    tracing::warn!(
                        drop_id = %created.drop_id,
                        slot = ?slot,
                        error = %safe_err,
                        "failed to re-read created demo drop under lifecycle_lock; rolling back orphan demo drop"
                    );
                    self.drop_service
                        .rollback_orphan_demo_drop_locked(
                            &_lifecycle_lock,
                            &created.drop_id,
                            &created.manifest.payment_hash,
                        )
                        .await;
                    first_err.get_or_insert(err);
                    continue;
                }
            };

            let post_now = current_unix_secs();
            let margin_secs =
                i64::try_from(self.config.settle_safety_margin_secs).unwrap_or(i64::MAX);
            if !persisted.is_demo
                || persisted.status != DropStatus::Pending
                || post_now.saturating_add(margin_secs) >= persisted.expiry_unix
                || is_ttl_expired(persisted.created_at, self.config.blob_ttl_secs, post_now)
            {
                if persisted.status == DropStatus::Pending {
                    self.drop_service
                        .rollback_orphan_demo_drop_locked(
                            &_lifecycle_lock,
                            &created.drop_id,
                            &created.manifest.payment_hash,
                        )
                        .await;
                }
                continue;
            }

            let entry = DemoDropEntry {
                slot,
                drop_id: created.drop_id.clone(),
                filename: created.manifest.filename,
                file_type: created.manifest.file_type,
                plaintext_size_bytes: created.manifest.plaintext_size_bytes,
                net_udt_base: persisted.net_udt_base,
                fee_base: persisted.fee_base,
                buyer_total_base: persisted.buyer_total_base,
                salt_b64url: created.salt_b64url,
                expires_at: persisted.expiry_unix,
                created_at: persisted.created_at,
            };

            self.drop_service.demo_registry().upsert_slot(entry).await;
            drop(_lifecycle_lock);
            replenished_count += 1;

            tracing::info!(
                drop_id = %created.drop_id,
                slot = ?slot,
                file_type = ?created.manifest.file_type,
                replenished_count,
                "replenished pre-seeded demo drop slot"
            );

            // Yield between Slot 1 and Slot 2 so arriving interactive uploads can preempt.
            tokio::task::yield_now().await;
        }

        if replenished_count == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }

        let active_slots = self
            .drop_service
            .demo_registry()
            .occupied_slots()
            .await
            .len();
        Ok(BootstrapReport {
            active_slots,
            replenished_count,
            yielded_or_contended,
        })
    }

    /// Spawns the reactive demo drop bootstrapper loop until `shutdown` signals `true` or closes.
    pub fn spawn(self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(
                Instant::now() + self.reconcile_interval,
                self.reconcile_interval,
            );
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut backoff_idx = 0usize;

            loop {
                if is_shutdown_signaled(&shutdown) {
                    break;
                }

                // Register and enable transition waiter BEFORE reconcile_once so concurrent transitions
                // occurring mid-bootstrap cannot be missed before entering select!.
                let mut notified = Box::pin(self.state_coordinator.transition_notifier().notified());
                notified.as_mut().enable();

                let retry_delay = match self
                    .reconcile_once_with_shutdown(current_unix_secs(), Some(&mut shutdown))
                    .await
                {
                    Ok(report) if report.active_slots >= DemoSlot::ALL.len() => {
                        backoff_idx = 0;
                        None
                    }
                    Ok(_) => {
                        let delay_ms = self.backoff_schedule_ms
                            [backoff_idx.min(self.backoff_schedule_ms.len() - 1)];
                        backoff_idx = (backoff_idx + 1).min(self.backoff_schedule_ms.len() - 1);
                        Some(Duration::from_millis(delay_ms))
                    }
                    Err(err) => {
                        let safe_err = redact_sensitive_text(&err.to_string());
                        tracing::warn!(
                            error = %safe_err,
                            "demo_bootstrapper reconcile attempt failed; retrying with bounded backoff"
                        );
                        let delay_ms = self.backoff_schedule_ms
                            [backoff_idx.min(self.backoff_schedule_ms.len() - 1)];
                        backoff_idx = (backoff_idx + 1).min(self.backoff_schedule_ms.len() - 1);
                        Some(Duration::from_millis(delay_ms))
                    }
                };

                if is_shutdown_signaled(&shutdown) {
                    break;
                }

                let sleep_fut = tokio::time::sleep(retry_delay.unwrap_or(Duration::ZERO));
                tokio::pin!(sleep_fut);

                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    () = &mut notified => {}
                    () = &mut sleep_fut, if retry_delay.is_some() => {}
                    _ = interval.tick() => {}
                }
            }
        })
    }
}
