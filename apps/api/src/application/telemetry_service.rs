//! Live 3-node telemetry aggregation and shared reverse-rebalance orchestration
//! (`FR-15`, `FR-16`, `NFR-5`, `AD-9`, `AD-12`).

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedRwLockWriteGuard, RwLock, RwLockWriteGuard, oneshot, watch};
use tokio::task::JoinHandle;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::state_coordinator::current_unix_secs;
use crate::domain::error::DomainError;
use crate::domain::models::{
    DropId, DropRecord, DropStatus, FileType, NodeHealth, RebalancerMode,
};
use crate::domain::ports::{DropRepository, FiberGateway};
use crate::domain::rebalance::{
    AUTO_REBALANCE_THRESHOLD_PERCENT, NodeBalanceSummary, REBALANCE_TARGET_PERCENT,
    compute_auto_rebalance_target, compute_manual_reset_target, compute_outbound_percent,
    is_below_rebalance_threshold, sum_node_udt_balances,
};

/// Exceeds the `2s` per-node RPC cap slightly so one slow node does not downgrade online peers (`NFR-8`).
pub const DEFAULT_TELEMETRY_NODE_HEALTH_TIMEOUT: Duration = Duration::from_millis(2_500);
pub const DEFAULT_RECENT_DROPS_LIMIT: usize = 20;
pub const CANONICAL_NODE_NAMES: [&str; 3] = ["Buyer", "KagiDrop_LSP", "Seller"];

const STATUS_LABEL_ONLINE: &str = "Online";
const STATUS_LABEL_OFFLINE: &str = "Offline / Degraded";

/// Live per-node telemetry view serialized by `GET /api/dashboard/telemetry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryNodeView {
    pub name: String,
    pub online: bool,
    pub status_label: String,
    pub local_balance_base: Option<String>,
    pub remote_balance_base: Option<String>,
    pub capacity_base: Option<String>,
    pub outbound_percent: Option<u8>,
    pub channel_count: Option<usize>,
}

/// Live per-channel UDT balance view (`null` balance strings when node is offline/degraded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryChannelView {
    pub node_name: String,
    pub channel_id: String,
    pub online: bool,
    pub local_balance_base: Option<String>,
    pub remote_balance_base: Option<String>,
    pub capacity_base: Option<String>,
}

/// Persistent non-rebalance LSP KPI counters (`AD-9`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryKpis {
    pub cumulative_lsp_fees_base: String,
    pub settled_drops: i64,
    pub auto_refunds_verified: i64,
}

/// Strictly non-secret drop summary projected into `/api/dashboard/telemetry` (`NFR-4`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryDropSummary {
    pub drop_id: DropId,
    pub filename: String,
    pub file_type: FileType,
    pub is_demo: bool,
    pub status: DropStatus,
    pub net_udt_base: String,
    pub fee_base: String,
    pub buyer_total_base: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub updated_at: i64,
}

/// Canonical `GET /api/dashboard/telemetry` payload matching `architecture.md §4.3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub nodes: Vec<TelemetryNodeView>,
    pub channels: Vec<TelemetryChannelView>,
    pub kpis: TelemetryKpis,
    pub rebalancer_mode: RebalancerMode,
    pub rebalancer_status: String,
    pub last_rebalance_unix: Option<i64>,
    pub buyer_below_threshold: bool,
    pub threshold_percent: u8,
    pub target_percent: u8,
    pub recent_drops: Vec<TelemetryDropSummary>,
}

/// Canonical `POST /api/dashboard/reset-channels` response payload (`AD-1`, `AD-9`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualResetResult {
    pub rebalanced_base: String,
    pub rebalancer_status: String,
}

/// Outcome returned by [`run_guarded_reverse_rebalance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebalanceOutcome {
    Skipped {
        reason: &'static str,
        rebalancer_status: String,
    },
    Rebalanced {
        rebalanced_base: u64,
        rebalancer_status: String,
    },
}

/// Mode selecting threshold and status semantics inside [`run_guarded_reverse_rebalance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebalanceTrigger {
    Auto,
    ManualReset,
}

/// Trait abstracting an exclusive write guard over `rebalance_lock` so callers may pass either
/// `&RwLockWriteGuard<'_, ()>` (`AutoRebalancer`) or `&OwnedRwLockWriteGuard<()>` (spawned manual reset).
pub trait RebalanceWriteLockProof: Send + Sync {}
impl RebalanceWriteLockProof for RwLockWriteGuard<'_, ()> {}
impl RebalanceWriteLockProof for OwnedRwLockWriteGuard<()> {}

/// Live 3-node telemetry service and Emergency Cut #2 manual rebalance entry point.
#[derive(Clone)]
pub struct TelemetryService {
    fiber_gateway: Arc<dyn FiberGateway>,
    drop_repo: Arc<dyn DropRepository>,
    rebalance_lock: Arc<RwLock<()>>,
    rebalancer_mode: RebalancerMode,
    node_health_timeout: Duration,
    recent_drops_limit: usize,
    active_reset_tasks: Arc<StdMutex<Vec<JoinHandle<()>>>>,
}

impl TelemetryService {
    #[must_use]
    pub fn new(
        fiber_gateway: Arc<dyn FiberGateway>,
        drop_repo: Arc<dyn DropRepository>,
        rebalance_lock: Arc<RwLock<()>>,
        rebalancer_mode: RebalancerMode,
    ) -> Self {
        Self {
            fiber_gateway,
            drop_repo,
            rebalance_lock,
            rebalancer_mode,
            node_health_timeout: DEFAULT_TELEMETRY_NODE_HEALTH_TIMEOUT,
            recent_drops_limit: DEFAULT_RECENT_DROPS_LIMIT,
            active_reset_tasks: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    /// Returns a shared handle to track reset/cleanup tasks for graceful shutdown draining.
    #[must_use]
    pub fn active_reset_tasks_handle(&self) -> Arc<StdMutex<Vec<JoinHandle<()>>>> {
        Arc::clone(&self.active_reset_tasks)
    }

    #[must_use]
    pub fn with_node_health_timeout(mut self, timeout: Duration) -> Self {
        self.node_health_timeout = timeout.max(Duration::from_millis(10));
        self
    }

    #[must_use]
    pub fn with_recent_drops_limit(mut self, limit: usize) -> Self {
        self.recent_drops_limit = limit.clamp(1, 100);
        self
    }

    /// Resets any stale `"Running"` `last_rebalance_status` left by a prior crash or hard kill.
    pub async fn clear_stale_running_status(
        drop_repo: &Arc<dyn DropRepository>,
    ) -> Result<(), DomainError> {
        let counters = drop_repo.get_telemetry_counters().await?;
        if counters.last_rebalance_status == "Running" {
            drop_repo
                .update_rebalance_status("Idle", None, current_unix_secs())
                .await?;
            tracing::warn!("cleared stale rebalance 'Running' status during startup recovery");
        }
        Ok(())
    }

    /// Awaits any detached manual reset and cleanup tasks during graceful shutdown so SQLite updates finish cleanly.
    pub async fn drain_pending_resets(&self) {
        loop {
            let handles = {
                let mut guard = self
                    .active_reset_tasks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard)
            };
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                let _ = handle.await;
            }
        }
    }

    /// Queries live 3-node `FiberGateway::node_health` (never cached) plus SQLite KPI counters
    /// and sanitized recent drops (`FR-15`, `NFR-5`).
    pub async fn snapshot(&self) -> Result<TelemetrySnapshot, DomainError> {
        let health_fut = tokio::time::timeout(
            self.node_health_timeout,
            self.fiber_gateway.node_health(),
        );
        let counters_fut = self.drop_repo.get_telemetry_counters();
        let drops_fut = self.drop_repo.list_recent_drops(self.recent_drops_limit);

        let (health_res, counters_res, drops_res) =
            tokio::join!(health_fut, counters_fut, drops_fut);

        let raw_nodes = match health_res {
            Ok(nodes) => nodes,
            Err(_) => {
                tracing::warn!(
                    timeout_ms = u64::try_from(self.node_health_timeout.as_millis()).unwrap_or(u64::MAX),
                    "telemetry node_health exceeded outer safety-net timeout; degrading all nodes"
                );
                Vec::new()
            }
        };

        let counters = counters_res?;
        let recent_records = drops_res?;

        let (nodes, channels, buyer_summary_opt) = project_nodes_and_channels(&raw_nodes);
        let buyer_online = buyer_summary_opt.is_some();
        let buyer_capacity_zero = buyer_summary_opt.is_some_and(|s| s.capacity_base == 0);
        let buyer_below_threshold = buyer_summary_opt
            .is_some_and(|summary| is_below_rebalance_threshold(summary.local_base, summary.capacity_base));

        let rebalancer_status = format_rebalancer_status(
            self.rebalancer_mode,
            &counters.last_rebalance_status,
            buyer_online,
            buyer_capacity_zero,
            buyer_below_threshold,
        );

        let recent_drops = recent_records
            .into_iter()
            .map(|rec| project_drop_summary(&rec))
            .collect();

        Ok(TelemetrySnapshot {
            nodes,
            channels,
            kpis: TelemetryKpis {
                cumulative_lsp_fees_base: counters.cumulative_lsp_fees_base,
                settled_drops: counters.settled_drops_count,
                auto_refunds_verified: counters.auto_refunds_count,
            },
            rebalancer_mode: self.rebalancer_mode,
            rebalancer_status,
            last_rebalance_unix: counters.last_rebalance_unix,
            buyer_below_threshold,
            threshold_percent: AUTO_REBALANCE_THRESHOLD_PERCENT,
            target_percent: REBALANCE_TARGET_PERCENT,
            recent_drops,
        })
    }

    /// Emergency Cut #2 manual channel liquidity reset (`POST /api/dashboard/reset-channels`).
    ///
    /// Acquires `rebalance_lock.try_write_owned()` immediately (returning `DomainError::Conflict`
    /// when busy) and executes inside a non-cancellable `tokio::spawn` task so client disconnects
    /// cannot strand `"Running"` status or leak mid-rebalance updates.
    pub async fn execute_manual_reset_channels(&self) -> Result<ManualResetResult, DomainError> {
        let write_guard = self.rebalance_lock.clone().try_write_owned().map_err(|_| {
            DomainError::Conflict(
                "channel liquidity rebalance or payment settlement lock is currently busy"
                    .to_string(),
            )
        })?;

        let fiber_gateway = Arc::clone(&self.fiber_gateway);
        let drop_repo = Arc::clone(&self.drop_repo);
        let node_health_timeout = self.node_health_timeout;
        let reset_tasks = Arc::clone(&self.active_reset_tasks);
        let (result_tx, result_rx) = oneshot::channel();

        let task_handle = tokio::spawn(async move {
            let res = async move {
                let outcome = run_guarded_reverse_rebalance_with_options(
                    &write_guard,
                    &fiber_gateway,
                    &drop_repo,
                    node_health_timeout,
                    RebalanceTrigger::ManualReset,
                    None,
                    Some(&reset_tasks),
                )
                .await?;

                match outcome {
                    RebalanceOutcome::Rebalanced {
                        rebalanced_base,
                        rebalancer_status,
                    } => Ok(ManualResetResult {
                        rebalanced_base: rebalanced_base.to_string(),
                        rebalancer_status,
                    }),
                    RebalanceOutcome::Skipped {
                        rebalancer_status, ..
                    } => Ok(ManualResetResult {
                        rebalanced_base: "0".to_string(),
                        rebalancer_status,
                    }),
                }
            }
            .await;
            let _ = result_tx.send(res);
        });

        {
            let mut active = self
                .active_reset_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            active.retain(|h| !h.is_finished());
            active.push(task_handle);
        }

        match result_rx.await {
            Ok(res) => res,
            Err(_) => Err(DomainError::Internal(
                "manual channel reset task panicked".to_string(),
            )),
        }
    }
}

/// Live Buyer node summary returned by [`fetch_buyer_balance_summary`].
pub(crate) enum BuyerBalanceProbe {
    Ready(NodeBalanceSummary),
    Offline,
    TimedOut,
}

/// Queries live `FiberGateway::node_health` within `node_health_timeout` and summarizes `Buyer`'s
/// ready UDT channel balances.
pub(crate) async fn fetch_buyer_balance_summary(
    fiber_gateway: &Arc<dyn FiberGateway>,
    node_health_timeout: Duration,
) -> BuyerBalanceProbe {
    let Ok(raw_nodes) = tokio::time::timeout(node_health_timeout, fiber_gateway.node_health()).await
    else {
        return BuyerBalanceProbe::TimedOut;
    };
    match raw_nodes.into_iter().find(|n| n.name == "Buyer" && n.online) {
        Some(buyer) => BuyerBalanceProbe::Ready(sum_node_udt_balances(&buyer.channels)),
        None => BuyerBalanceProbe::Offline,
    }
}

struct RunningStatusCleanupGuard {
    drop_repo: Arc<dyn DropRepository>,
    active_reset_tasks: Option<Arc<StdMutex<Vec<JoinHandle<()>>>>>,
    fallback_status: String,
    fallback_unix: Option<i64>,
    armed: bool,
}

impl RunningStatusCleanupGuard {
    fn new(
        drop_repo: Arc<dyn DropRepository>,
        active_reset_tasks: Option<Arc<StdMutex<Vec<JoinHandle<()>>>>>,
    ) -> Self {
        Self {
            drop_repo,
            active_reset_tasks,
            fallback_status: "Failed: Rebalance interrupted".to_string(),
            fallback_unix: None,
            armed: true,
        }
    }

    fn set_fallback(&mut self, status: String, last_rebalance_unix: Option<i64>) {
        self.fallback_status = status;
        self.fallback_unix = last_rebalance_unix;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RunningStatusCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let drop_repo = Arc::clone(&self.drop_repo);
            let status = self.fallback_status.clone();
            let last_unix = self.fallback_unix;
            let cleanup_handle = handle.spawn(async move {
                let _ = drop_repo
                    .update_rebalance_status(&status, last_unix, current_unix_secs())
                    .await;
            });
            if let Some(tasks) = &self.active_reset_tasks {
                let mut active = tasks.lock().unwrap_or_else(|e| e.into_inner());
                active.retain(|h| !h.is_finished());
                active.push(cleanup_handle);
            }
        }
    }
}

fn is_watch_shutdown(rx: Option<&watch::Receiver<bool>>) -> bool {
    rx.is_some_and(|r| *r.borrow() || r.has_changed().is_err())
}

fn safe_public_rebalance_failure_status(err: &DomainError) -> &'static str {
    match err {
        DomainError::UpstreamRpc(_) => "Failed: Upstream Fiber RPC error",
        DomainError::ServiceUnavailable { .. } => "Failed: Fiber node unavailable",
        DomainError::Conflict(_) => "Failed: Rebalance conflict",
        DomainError::InvalidInput(_) => "Failed: Invalid rebalance request",
        _ => "Failed: Internal rebalance error",
    }
}

/// Executes a circular reverse rebalance (`Seller -> KagiDrop_LSP -> Buyer`) under a caller-held
/// exclusive `rebalance_lock.write()` guard (`AD-9`, `FR-16`).
///
/// Re-queries live `FiberGateway::node_health()` inside the lock for TOCTOU safety, never calls
/// `execute_reverse_rebalance(0)`, never acquires `lifecycle_lock`, and never modifies
/// `cumulative_lsp_fees_base`, `settled_drops_count`, or `auto_refunds_count`.
pub async fn run_guarded_reverse_rebalance<G: RebalanceWriteLockProof>(
    write_guard: &G,
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_repo: &Arc<dyn DropRepository>,
    node_health_timeout: Duration,
    trigger: RebalanceTrigger,
) -> Result<RebalanceOutcome, DomainError> {
    run_guarded_reverse_rebalance_with_options(
        write_guard,
        fiber_gateway,
        drop_repo,
        node_health_timeout,
        trigger,
        None,
        None,
    )
    .await
}

/// Executes a circular reverse rebalance under `write_guard` with optional cooperative shutdown
/// checks and shutdown-tracked cleanup handles (`AD-9`, `FR-16`).
pub async fn run_guarded_reverse_rebalance_with_options<G: RebalanceWriteLockProof>(
    _write_guard: &G,
    fiber_gateway: &Arc<dyn FiberGateway>,
    drop_repo: &Arc<dyn DropRepository>,
    node_health_timeout: Duration,
    trigger: RebalanceTrigger,
    shutdown_rx: Option<&watch::Receiver<bool>>,
    active_reset_tasks: Option<&Arc<StdMutex<Vec<JoinHandle<()>>>>>,
) -> Result<RebalanceOutcome, DomainError> {
    if is_watch_shutdown(shutdown_rx) {
        return Ok(RebalanceOutcome::Skipped {
            reason: "shutdown",
            rebalancer_status: "Idle".to_string(),
        });
    }

    let summary = match fetch_buyer_balance_summary(fiber_gateway, node_health_timeout).await {
        BuyerBalanceProbe::Ready(summary) => summary,
        BuyerBalanceProbe::TimedOut => {
            return match trigger {
                RebalanceTrigger::Auto => Ok(RebalanceOutcome::Skipped {
                    reason: "buyer_health_timeout",
                    rebalancer_status: "Idle (Buyer Offline)".to_string(),
                }),
                RebalanceTrigger::ManualReset => Err(DomainError::ServiceUnavailable {
                    message: "Buyer Fiber node health check timed out before rebalance".to_string(),
                    retry_after_secs: Some(5),
                }),
            };
        }
        BuyerBalanceProbe::Offline => {
            return match trigger {
                RebalanceTrigger::Auto => Ok(RebalanceOutcome::Skipped {
                    reason: "buyer_offline",
                    rebalancer_status: "Idle (Buyer Offline)".to_string(),
                }),
                RebalanceTrigger::ManualReset => Err(DomainError::ServiceUnavailable {
                    message: "Buyer Fiber node is offline; cannot execute reverse rebalance"
                        .to_string(),
                    retry_after_secs: Some(5),
                }),
            };
        }
    };

    if is_watch_shutdown(shutdown_rx) {
        return Ok(RebalanceOutcome::Skipped {
            reason: "shutdown",
            rebalancer_status: "Idle".to_string(),
        });
    }

    if summary.capacity_base == 0 {
        return match trigger {
            RebalanceTrigger::Auto => Ok(RebalanceOutcome::Skipped {
                reason: "zero_capacity",
                rebalancer_status: "Idle (No Active Buyer UDT Capacity)".to_string(),
            }),
            RebalanceTrigger::ManualReset => Err(DomainError::ServiceUnavailable {
                message: "Buyer Fiber node has zero ready UDT channel capacity".to_string(),
                retry_after_secs: Some(5),
            }),
        };
    }

    let target = match trigger {
        RebalanceTrigger::Auto => {
            compute_auto_rebalance_target(summary.local_base, summary.capacity_base)?
        }
        RebalanceTrigger::ManualReset => {
            compute_manual_reset_target(summary.local_base, summary.capacity_base)?
        }
    };

    if target == 0 {
        return match trigger {
            RebalanceTrigger::Auto => Ok(RebalanceOutcome::Skipped {
                reason: "above_threshold",
                rebalancer_status: "Idle (Healthy)".to_string(),
            }),
            RebalanceTrigger::ManualReset => {
                let status = "Skipped (Healthy >= 60%)".to_string();
                let now = current_unix_secs();
                drop_repo
                    .update_rebalance_status(&status, None, now)
                    .await?;
                tracing::info!(
                    buyer_outbound_base = %summary.local_base,
                    buyer_capacity_base = %summary.capacity_base,
                    status = %status,
                    "manual channel reset skipped; Buyer outbound already >= 60%"
                );
                Ok(RebalanceOutcome::Skipped {
                    reason: "already_healthy_60",
                    rebalancer_status: status,
                })
            }
        };
    }

    drop_repo
        .update_rebalance_status("Running", None, current_unix_secs())
        .await?;
    let mut running_guard =
        RunningStatusCleanupGuard::new(Arc::clone(drop_repo), active_reset_tasks.cloned());

    tracing::info!(
        trigger = ?trigger,
        buyer_outbound_base = %summary.local_base,
        buyer_capacity_base = %summary.capacity_base,
        target_udt_base = target,
        "starting guarded circular reverse rebalance"
    );

    match fiber_gateway.execute_reverse_rebalance(target).await {
        Ok(()) => {
            let done_unix = current_unix_secs();
            let status = format!("Rebalanced +{target} base UDT");
            running_guard.set_fallback(status.clone(), Some(done_unix));
            let mut persisted = false;
            for attempt in 0..2 {
                match drop_repo
                    .update_rebalance_status(&status, Some(done_unix), done_unix)
                    .await
                {
                    Ok(()) => {
                        persisted = true;
                        break;
                    }
                    Err(repo_err) if attempt == 0 => {
                        let safe_err = redact_sensitive_text(&repo_err.to_string());
                        tracing::warn!(
                            error = %safe_err,
                            "retrying telemetry_counters rebalance status persistence after transient error"
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Err(repo_err) => {
                        let safe_err = redact_sensitive_text(&repo_err.to_string());
                        tracing::error!(
                            error = %safe_err,
                            "rebalance succeeded on Fiber but failed to persist final SQLite status; deferring cleanup retry"
                        );
                    }
                }
            }
            if persisted {
                running_guard.disarm();
            }
            tracing::info!(
                trigger = ?trigger,
                target_udt_base = target,
                status = %status,
                persisted,
                "completed guarded circular reverse rebalance"
            );
            Ok(RebalanceOutcome::Rebalanced {
                rebalanced_base: target,
                rebalancer_status: status,
            })
        }
        Err(err) => {
            let scrubbed = redact_sensitive_text(&err.to_string());
            let failed_status = safe_public_rebalance_failure_status(&err);
            match drop_repo
                .update_rebalance_status(failed_status, None, current_unix_secs())
                .await
            {
                Ok(()) => running_guard.disarm(),
                Err(repo_err) => {
                    let safe_repo_err = redact_sensitive_text(&repo_err.to_string());
                    tracing::error!(
                        error = %safe_repo_err,
                        "failed to persist rebalance failure status"
                    );
                }
            }
            tracing::warn!(
                trigger = ?trigger,
                target_udt_base = target,
                error = %scrubbed,
                "guarded circular reverse rebalance failed"
            );
            Err(err)
        }
    }
}

fn project_nodes_and_channels(
    raw_nodes: &[NodeHealth],
) -> (
    Vec<TelemetryNodeView>,
    Vec<TelemetryChannelView>,
    Option<NodeBalanceSummary>,
) {
    let mut nodes = Vec::with_capacity(CANONICAL_NODE_NAMES.len());
    let mut channels = Vec::new();
    let mut buyer_online_summary = None;

    for canonical_name in CANONICAL_NODE_NAMES {
        match raw_nodes.iter().find(|n| n.name == canonical_name) {
            Some(node) if node.online => {
                let summary = sum_node_udt_balances(&node.channels);
                let outbound_percent =
                    compute_outbound_percent(summary.local_base, summary.capacity_base);
                if canonical_name == "Buyer" {
                    buyer_online_summary = Some(summary);
                }
                nodes.push(TelemetryNodeView {
                    name: canonical_name.to_string(),
                    online: true,
                    status_label: STATUS_LABEL_ONLINE.to_string(),
                    local_balance_base: Some(summary.local_base.to_string()),
                    remote_balance_base: Some(summary.remote_base.to_string()),
                    capacity_base: Some(summary.capacity_base.to_string()),
                    outbound_percent: Some(outbound_percent),
                    channel_count: Some(summary.channel_count),
                });
                for ch in &node.channels {
                    channels.push(TelemetryChannelView {
                        node_name: canonical_name.to_string(),
                        channel_id: ch.channel_id.clone(),
                        online: true,
                        local_balance_base: Some(ch.local_balance_base.to_string()),
                        remote_balance_base: Some(ch.remote_balance_base.to_string()),
                        capacity_base: Some(ch.capacity_base.to_string()),
                    });
                }
            }
            Some(node) => {
                nodes.push(offline_node_view(canonical_name));
                for ch in &node.channels {
                    channels.push(TelemetryChannelView {
                        node_name: canonical_name.to_string(),
                        channel_id: ch.channel_id.clone(),
                        online: false,
                        local_balance_base: None,
                        remote_balance_base: None,
                        capacity_base: None,
                    });
                }
            }
            None => {
                nodes.push(offline_node_view(canonical_name));
            }
        }
    }

    (nodes, channels, buyer_online_summary)
}

fn offline_node_view(name: &str) -> TelemetryNodeView {
    TelemetryNodeView {
        name: name.to_string(),
        online: false,
        status_label: STATUS_LABEL_OFFLINE.to_string(),
        local_balance_base: None,
        remote_balance_base: None,
        capacity_base: None,
        outbound_percent: None,
        channel_count: None,
    }
}

fn format_rebalancer_status(
    mode: RebalancerMode,
    persisted_status: &str,
    buyer_online: bool,
    buyer_capacity_zero: bool,
    buyer_below_threshold: bool,
) -> String {
    if persisted_status == "Running" {
        return "Running".to_string();
    }
    if mode == RebalancerMode::Auto {
        if !buyer_online {
            return "Idle (Buyer Offline)".to_string();
        }
        if buyer_capacity_zero {
            return "Idle (No Active Buyer UDT Capacity)".to_string();
        }
        if buyer_below_threshold {
            return "Pending Rebalance (< 25%)".to_string();
        }
    } else if persisted_status != "Idle" {
        if !buyer_online {
            return "Manual (Buyer Offline)".to_string();
        }
        if buyer_capacity_zero {
            return "Manual (No Active Buyer UDT Capacity)".to_string();
        }
    }
    if persisted_status != "Idle" {
        let mut safe = redact_sensitive_text(persisted_status);
        const MAX_STATUS_LEN: usize = 160;
        if safe.len() > MAX_STATUS_LEN {
            let mut end = MAX_STATUS_LEN;
            while !safe.is_char_boundary(end) {
                end -= 1;
            }
            safe.truncate(end);
            safe.push_str("...");
        }
        return safe;
    }
    match mode {
        RebalancerMode::Manual => "Manual (Idle)".to_string(),
        RebalancerMode::Auto => "Idle (Healthy)".to_string(),
    }
}

#[derive(Deserialize)]
struct ManifestDisplayFields {
    filename: String,
    file_type: FileType,
}

fn project_drop_summary(record: &DropRecord) -> TelemetryDropSummary {
    let (filename, file_type) = match serde_json::from_str::<ManifestDisplayFields>(&record.manifest_json)
    {
        Ok(fields) => (fields.filename, fields.file_type),
        Err(err) => {
            tracing::warn!(
                drop_id = %record.drop_id,
                error = %redact_sensitive_text(&err.to_string()),
                "corrupt manifest_json in recent_drops telemetry projection; using fallback display metadata"
            );
            let fallback_type = match record.preview_content_type.as_str() {
                "image/jpeg" => FileType::Jpeg,
                "image/webp" => FileType::Webp,
                "application/json" => FileType::Zip,
                _ => FileType::Png,
            };
            ("unknown".to_string(), fallback_type)
        }
    };

    TelemetryDropSummary {
        drop_id: record.drop_id.clone(),
        filename,
        file_type,
        is_demo: record.is_demo,
        status: record.status,
        net_udt_base: record.net_udt_base.clone(),
        fee_base: record.fee_base.clone(),
        buyer_total_base: record.buyer_total_base.clone(),
        created_at: record.created_at,
        expires_at: record.expiry_unix,
        updated_at: record.updated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zeroize::Zeroizing;

    use crate::domain::models::{
        ChannelBalance, HoldInvoiceCreated, HoldInvoiceParams, InvoiceState, PaymentResult,
        TelemetryCounters,
    };
    use crate::domain::ports::CounterDelta;

    struct StubGateway {
        health: StdMutex<Vec<NodeHealth>>,
        health_delay: Duration,
        rebalance_calls: AtomicUsize,
        rebalance_err: StdMutex<Option<DomainError>>,
    }

    impl StubGateway {
        fn new(health: Vec<NodeHealth>) -> Self {
            Self {
                health: StdMutex::new(health),
                health_delay: Duration::ZERO,
                rebalance_calls: AtomicUsize::new(0),
                rebalance_err: StdMutex::new(None),
            }
        }
    }

    #[async_trait]
    impl FiberGateway for StubGateway {
        async fn seller_new_hold_invoice(
            &self,
            _params: HoldInvoiceParams,
        ) -> Result<HoldInvoiceCreated, DomainError> {
            unreachable!()
        }
        async fn seller_get_invoice(&self, _ph: &str) -> Result<InvoiceState, DomainError> {
            unreachable!()
        }
        async fn seller_settle_invoice(
            &self,
            _ph: &str,
            _preimage: &Zeroizing<[u8; 32]>,
        ) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn seller_cancel_invoice(&self, _ph: &str) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn buyer_send_payment(
            &self,
            _invoice: &str,
            _max_fee_amount: u64,
            _max_fee_rate: u64,
        ) -> Result<PaymentResult, DomainError> {
            unreachable!()
        }
        async fn buyer_get_payment(&self, _ph: &str) -> Result<PaymentResult, DomainError> {
            unreachable!()
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            if !self.health_delay.is_zero() {
                tokio::time::sleep(self.health_delay).await;
            }
            self.health.lock().unwrap().clone()
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            assert!(amount_udt_base > 0, "must never call execute_reverse_rebalance(0)");
            self.rebalance_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.rebalance_err.lock().unwrap().clone() {
                return Err(err);
            }
            let mut nodes = self.health.lock().unwrap();
            if let Some(buyer) = nodes.iter_mut().find(|n| n.name == "Buyer")
                && let Some(ch) = buyer.channels.first_mut()
            {
                ch.local_balance_base = ch.local_balance_base.saturating_add(amount_udt_base);
                ch.remote_balance_base = ch.remote_balance_base.saturating_sub(amount_udt_base);
            }
            Ok(())
        }
    }

    struct StubRepo {
        counters: StdMutex<TelemetryCounters>,
        drops: StdMutex<Vec<DropRecord>>,
        status_updates: StdMutex<Vec<(String, Option<i64>)>>,
    }

    impl StubRepo {
        fn new(drops: Vec<DropRecord>) -> Self {
            Self {
                counters: StdMutex::new(TelemetryCounters {
                    cumulative_lsp_fees_base: "750000000".to_string(),
                    settled_drops_count: 1,
                    auto_refunds_count: 0,
                    last_rebalance_unix: Some(1_700_000_000),
                    last_rebalance_status: "Idle".to_string(),
                    updated_at: 1_700_000_000,
                }),
                drops: StdMutex::new(drops),
                status_updates: StdMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl DropRepository for StubRepo {
        async fn insert_drop(&self, _record: &DropRecord) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn get_drop(&self, _drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
            unreachable!()
        }
        async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
            unreachable!()
        }
        async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError> {
            Ok(self.drops.lock().unwrap().iter().take(limit).cloned().collect())
        }
        async fn cas_transition(
            &self,
            _drop_id: &DropId,
            _expected_from: &[DropStatus],
            _new_status: DropStatus,
            _settled_preimage_hex: Option<&str>,
            _counter_delta: CounterDelta,
            _updated_at: i64,
        ) -> Result<bool, DomainError> {
            unreachable!()
        }
        async fn update_reissued_invoice(
            &self,
            _drop_id: &DropId,
            _hold_invoice: &str,
            _manifest_json: &str,
            _expiry_unix: i64,
            _updated_at: i64,
        ) -> Result<bool, DomainError> {
            unreachable!()
        }
        async fn update_rebalance_status(
            &self,
            status: &str,
            last_rebalance_unix: Option<i64>,
            updated_at: i64,
        ) -> Result<(), DomainError> {
            self.status_updates
                .lock()
                .unwrap()
                .push((status.to_string(), last_rebalance_unix));
            let mut c = self.counters.lock().unwrap();
            c.last_rebalance_status = status.to_string();
            if let Some(ts) = last_rebalance_unix {
                c.last_rebalance_unix = Some(ts);
            }
            c.updated_at = updated_at;
            Ok(())
        }
        async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
            Ok(self.counters.lock().unwrap().clone())
        }
        async fn purge_expired_drops(&self, _cutoff: i64) -> Result<Vec<DropId>, DomainError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn snapshot_normalizes_offline_nodes_forces_null_balances_and_redacts_secrets() {
        let drop_id = DropId::new();
        let record = DropRecord {
            drop_id: drop_id.clone(),
            is_demo: true,
            status: DropStatus::Settled,
            payment_hash: "aa".repeat(32),
            hold_invoice: "fib1hold_SECRET_INVOICE".to_string(),
            seller_token_hash: "SECRET_SELLER_TOKEN_HASH".to_string(),
            net_udt_base: "50000000000".to_string(),
            fee_base: "750000000".to_string(),
            buyer_total_base: "50750000000".to_string(),
            manifest_json: serde_json::json!({
                "filename": "Hero_Sculpt_Studio_HD.png",
                "file_type": "png",
                "worker_signature": "SECRET_SIG_MARKER"
            })
            .to_string(),
            preview_object_key: "previews/x.png".to_string(),
            preview_content_type: "image/png".to_string(),
            ciphertext_object_key: "blobs/x.enc".to_string(),
            settled_preimage_hex: Some("SECRET_PREIMAGE_K".repeat(4)),
            expiry_unix: 1_750_001_800,
            created_at: 1_750_000_000,
            updated_at: 1_750_000_010,
        };

        // Intentionally supply out-of-order nodes and synthetic channels on an `online: false` node
        let gw = Arc::new(StubGateway::new(vec![
            NodeHealth {
                name: "Seller".to_string(),
                online: true,
                channels: vec![ChannelBalance {
                    channel_id: "0x22".to_string(),
                    local_balance_base: 1_000_000_000_000,
                    remote_balance_base: 1_000_000_000_000,
                    capacity_base: 2_000_000_000_000,
                }],
            },
            NodeHealth {
                name: "KagiDrop_LSP".to_string(),
                online: false,
                channels: vec![ChannelBalance {
                    channel_id: "0x99".to_string(),
                    local_balance_base: 999,
                    remote_balance_base: 888,
                    capacity_base: 1_887,
                }],
            },
            NodeHealth {
                name: "Buyer".to_string(),
                online: true,
                channels: vec![ChannelBalance {
                    channel_id: "0x11".to_string(),
                    local_balance_base: 400_000_000_000,
                    remote_balance_base: 1_600_000_000_000,
                    capacity_base: 2_000_000_000_000,
                }],
            },
        ]));
        let repo = Arc::new(StubRepo::new(vec![record]));
        let svc = TelemetryService::new(
            gw,
            repo,
            Arc::new(RwLock::new(())),
            RebalancerMode::Auto,
        );

        let snap = svc.snapshot().await.unwrap();
        assert_eq!(snap.nodes.len(), 3);
        assert_eq!(snap.nodes[0].name, "Buyer");
        assert!(snap.nodes[0].online);
        assert_eq!(snap.nodes[0].status_label, "Online");
        assert_eq!(snap.nodes[0].outbound_percent, Some(20));
        assert!(snap.buyer_below_threshold);

        assert_eq!(snap.nodes[1].name, "KagiDrop_LSP");
        assert!(!snap.nodes[1].online);
        assert_eq!(snap.nodes[1].status_label, "Offline / Degraded");
        assert_eq!(snap.nodes[1].local_balance_base, None);
        assert_eq!(snap.nodes[1].remote_balance_base, None);
        assert_eq!(snap.nodes[1].capacity_base, None);
        assert_eq!(snap.nodes[1].outbound_percent, None);
        assert_eq!(snap.nodes[1].channel_count, None);

        let lsp_chan = snap.channels.iter().find(|c| c.node_name == "KagiDrop_LSP").unwrap();
        assert!(!lsp_chan.online);
        assert_eq!(lsp_chan.local_balance_base, None);
        assert_eq!(lsp_chan.remote_balance_base, None);
        assert_eq!(lsp_chan.capacity_base, None);

        assert_eq!(snap.nodes[2].name, "Seller");
        assert!(snap.nodes[2].online);
        assert_eq!(snap.rebalancer_status, "Pending Rebalance (< 25%)");
        assert_eq!(snap.kpis.settled_drops, 1);
        assert_eq!(snap.kpis.auto_refunds_verified, 0);
        assert_eq!(snap.kpis.cumulative_lsp_fees_base, "750000000");

        let json_str = serde_json::to_string(&snap).unwrap();
        for forbidden in [
            "SECRET_INVOICE",
            "SECRET_SELLER_TOKEN_HASH",
            "SECRET_SIG_MARKER",
            "SECRET_PREIMAGE_K",
            "seller_token",
            "hold_invoice",
            "manifest_json",
            "settled_preimage_hex",
        ] {
            assert!(!json_str.contains(forbidden), "leaked forbidden field/secret {forbidden}");
        }

        // Verify all remaining `format_rebalancer_status` Idle branches in Auto mode
        assert_eq!(
            format_rebalancer_status(RebalancerMode::Auto, "Idle", true, false, false),
            "Idle (Healthy)"
        );
        assert_eq!(
            format_rebalancer_status(RebalancerMode::Auto, "Idle", false, false, false),
            "Idle (Buyer Offline)"
        );
        assert_eq!(
            format_rebalancer_status(RebalancerMode::Auto, "Idle", true, true, false),
            "Idle (No Active Buyer UDT Capacity)"
        );
    }

    #[tokio::test]
    async fn snapshot_safety_net_timeout_degrades_all_three_nodes_cleanly() {
        let mut gw = StubGateway::new(vec![NodeHealth {
            name: "Buyer".to_string(),
            online: true,
            channels: vec![],
        }]);
        gw.health_delay = Duration::from_millis(200);
        let gw_arc = Arc::new(gw);
        let svc_manual = TelemetryService::new(
            gw_arc.clone(),
            Arc::new(StubRepo::new(Vec::new())),
            Arc::new(RwLock::new(())),
            RebalancerMode::Manual,
        )
        .with_node_health_timeout(Duration::from_millis(30));

        let snap_manual = svc_manual.snapshot().await.unwrap();
        assert_eq!(snap_manual.nodes.len(), 3);
        assert!(snap_manual.channels.is_empty());
        assert!(!snap_manual.buyer_below_threshold);
        assert!(
            snap_manual
                .nodes
                .iter()
                .all(|n| !n.online && n.status_label == "Offline / Degraded")
        );
        assert!(snap_manual.nodes.iter().all(|n| n.local_balance_base.is_none()));
        assert_eq!(snap_manual.rebalancer_status, "Manual (Idle)");

        let svc_auto = TelemetryService::new(
            gw_arc,
            Arc::new(StubRepo::new(Vec::new())),
            Arc::new(RwLock::new(())),
            RebalancerMode::Auto,
        )
        .with_node_health_timeout(Duration::from_millis(30));
        let snap_auto = svc_auto.snapshot().await.unwrap();
        assert_eq!(snap_auto.rebalancer_status, "Idle (Buyer Offline)");
        assert!(snap_auto.channels.is_empty());
        assert!(!snap_auto.buyer_below_threshold);
    }

    #[tokio::test]
    async fn manual_reset_handles_conflict_offline_healthy_and_rpc_error_scrubbing() {
        let lock = Arc::new(RwLock::new(()));
        let gw = Arc::new(StubGateway::new(vec![NodeHealth {
            name: "Buyer".to_string(),
            online: true,
            channels: vec![ChannelBalance {
                channel_id: "0x11".to_string(),
                local_balance_base: 1_200_000_000_000,
                remote_balance_base: 800_000_000_000,
                capacity_base: 2_000_000_000_000,
            }],
        }]));
        let repo = Arc::new(StubRepo::new(Vec::new()));
        let svc = TelemetryService::new(
            gw.clone(),
            repo.clone(),
            Arc::clone(&lock),
            RebalancerMode::Manual,
        );

        // 1. Lock contention -> Conflict
        let held = lock.read().await;
        let err = svc.execute_manual_reset_channels().await.unwrap_err();
        assert!(matches!(err, DomainError::Conflict(_)));
        drop(held);

        // 2. Already >= 60% -> short-circuits "0" and preserves last_rebalance_unix (None passed)
        let res = svc.execute_manual_reset_channels().await.unwrap();
        assert_eq!(res.rebalanced_base, "0");
        assert_eq!(res.rebalancer_status, "Skipped (Healthy >= 60%)");
        assert_eq!(gw.rebalance_calls.load(Ordering::SeqCst), 0);
        assert_eq!(repo.get_telemetry_counters().await.unwrap().last_rebalance_unix, Some(1_700_000_000));

        // 3. Buyer < 60% + RPC error with internal URL + secret -> bounded safe Failed status & zero KPI mutation
        gw.health.lock().unwrap()[0].channels[0].local_balance_base = 500_000_000_000;
        *gw.rebalance_err.lock().unwrap() = Some(DomainError::UpstreamRpc(
            "[fnn-seller] RPC 'send_payment' error: http://rpcuser:rpcpass@fnn-seller:8227 seller_token=supersecret123".to_string(),
        ));
        let rpc_err = svc.execute_manual_reset_channels().await.unwrap_err();
        assert!(matches!(rpc_err, DomainError::UpstreamRpc(_)));
        let counters = repo.get_telemetry_counters().await.unwrap();
        assert_eq!(counters.last_rebalance_status, "Failed: Upstream Fiber RPC error");
        assert!(!counters.last_rebalance_status.contains("supersecret123"));
        assert!(!counters.last_rebalance_status.contains("fnn-seller:8227"));
        assert_eq!(counters.cumulative_lsp_fees_base, "750000000");
        assert_eq!(counters.settled_drops_count, 1);

        // 4. Stale Running status cleared on startup helper
        repo.update_rebalance_status("Running", None, 1_700_000_001)
            .await
            .unwrap();
        let repo_dyn: Arc<dyn DropRepository> = repo.clone();
        TelemetryService::clear_stale_running_status(&repo_dyn)
            .await
            .unwrap();
        assert_eq!(repo.get_telemetry_counters().await.unwrap().last_rebalance_status, "Idle");

        // 5. Buyer offline -> ServiceUnavailable
        gw.health.lock().unwrap()[0].online = false;
        let off_err = svc.execute_manual_reset_channels().await.unwrap_err();
        assert!(matches!(off_err, DomainError::ServiceUnavailable { .. }));
    }

    #[tokio::test]
    async fn manual_reset_survives_caller_future_abort_without_orphaning_running_status() {
        struct DelayedRebalanceGateway {
            health: StdMutex<Vec<NodeHealth>>,
            started: tokio::sync::Notify,
            allow_finish: tokio::sync::Notify,
        }

        #[async_trait]
        impl FiberGateway for DelayedRebalanceGateway {
            async fn seller_new_hold_invoice(
                &self,
                _params: HoldInvoiceParams,
            ) -> Result<HoldInvoiceCreated, DomainError> {
                unreachable!()
            }
            async fn seller_get_invoice(&self, _ph: &str) -> Result<InvoiceState, DomainError> {
                unreachable!()
            }
            async fn seller_settle_invoice(
                &self,
                _ph: &str,
                _preimage: &Zeroizing<[u8; 32]>,
            ) -> Result<(), DomainError> {
                unreachable!()
            }
            async fn seller_cancel_invoice(&self, _ph: &str) -> Result<(), DomainError> {
                unreachable!()
            }
            async fn buyer_send_payment(
                &self,
                _invoice: &str,
                _max_fee_amount: u64,
                _max_fee_rate: u64,
            ) -> Result<PaymentResult, DomainError> {
                unreachable!()
            }
            async fn buyer_get_payment(&self, _ph: &str) -> Result<PaymentResult, DomainError> {
                unreachable!()
            }
            async fn node_health(&self) -> Vec<NodeHealth> {
                self.health.lock().unwrap().clone()
            }
            async fn execute_reverse_rebalance(
                &self,
                amount_udt_base: u64,
            ) -> Result<(), DomainError> {
                self.started.notify_one();
                self.allow_finish.notified().await;
                let mut nodes = self.health.lock().unwrap();
                if let Some(ch) = nodes[0].channels.first_mut() {
                    ch.local_balance_base += amount_udt_base;
                    ch.remote_balance_base -= amount_udt_base;
                }
                Ok(())
            }
        }

        let gw = Arc::new(DelayedRebalanceGateway {
            health: StdMutex::new(vec![NodeHealth {
                name: "Buyer".to_string(),
                online: true,
                channels: vec![ChannelBalance {
                    channel_id: "0x11".to_string(),
                    local_balance_base: 400_000,
                    remote_balance_base: 1_600_000,
                    capacity_base: 2_000_000,
                }],
            }]),
            started: tokio::sync::Notify::new(),
            allow_finish: tokio::sync::Notify::new(),
        });
        let repo = Arc::new(StubRepo::new(Vec::new()));
        let lock = Arc::new(RwLock::new(()));
        let svc = Arc::new(TelemetryService::new(
            gw.clone(),
            repo.clone(),
            Arc::clone(&lock),
            RebalancerMode::Manual,
        ));

        let svc_task = Arc::clone(&svc);
        let handle = tokio::spawn(async move { svc_task.execute_manual_reset_channels().await });
        gw.started.notified().await;
        // Abort outer HTTP caller task while rebalance is mid-flight
        handle.abort();
        let _ = handle.await;

        assert_eq!(
            repo.get_telemetry_counters().await.unwrap().last_rebalance_status,
            "Running"
        );
        // Lock must remain held by non-cancellable spawned rebalance until it completes
        assert!(lock.try_read().is_err());

        gw.allow_finish.notify_one();
        svc.drain_pending_resets().await;
        let status = repo.get_telemetry_counters().await.unwrap().last_rebalance_status;
        assert_eq!(status, "Rebalanced +800000 base UDT");
        assert!(lock.try_read().is_ok());
    }
}
