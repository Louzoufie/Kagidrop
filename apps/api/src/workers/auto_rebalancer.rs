//! Circular Auto-Rebalancer worker maintaining Buyer UDT liquidity (`FR-16`, `NFR-2`, `AD-9`).

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{Notify, RwLock, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::adapters::logging::redact_sensitive_text;
use crate::application::telemetry_service::{
    BuyerBalanceProbe, DEFAULT_TELEMETRY_NODE_HEALTH_TIMEOUT, RebalanceOutcome, RebalanceTrigger,
    fetch_buyer_balance_summary, run_guarded_reverse_rebalance_with_options,
};
use crate::domain::models::RebalancerMode;
use crate::domain::ports::{DropRepository, FiberGateway};
use crate::domain::rebalance::compute_auto_rebalance_target;

pub const DEFAULT_REBALANCE_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Background worker checking `Buyer fnn` outbound UDT balance on `10s` intervals and post-transition
/// notifications, triggering serialized `Seller -> KagiDrop_LSP -> Buyer` reverse rebalances when `< 25%`.
pub struct AutoRebalancer {
    fiber_gateway: Arc<dyn FiberGateway>,
    drop_repo: Arc<dyn DropRepository>,
    rebalance_lock: Arc<RwLock<()>>,
    transition_notify: Arc<Notify>,
    rebalancer_mode: RebalancerMode,
    check_interval: Duration,
    node_health_timeout: Duration,
    shutdown_rx: watch::Receiver<bool>,
    active_reset_tasks: Option<Arc<StdMutex<Vec<JoinHandle<()>>>>>,
}

fn is_shutdown_signaled(shutdown_rx: &watch::Receiver<bool>) -> bool {
    *shutdown_rx.borrow() || shutdown_rx.has_changed().is_err()
}

impl AutoRebalancer {
    #[must_use]
    pub fn new(
        fiber_gateway: Arc<dyn FiberGateway>,
        drop_repo: Arc<dyn DropRepository>,
        rebalance_lock: Arc<RwLock<()>>,
        transition_notify: Arc<Notify>,
        rebalancer_mode: RebalancerMode,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            fiber_gateway,
            drop_repo,
            rebalance_lock,
            transition_notify,
            rebalancer_mode,
            check_interval: DEFAULT_REBALANCE_CHECK_INTERVAL,
            node_health_timeout: DEFAULT_TELEMETRY_NODE_HEALTH_TIMEOUT,
            shutdown_rx,
            active_reset_tasks: None,
        }
    }

    /// Attaches the shared shutdown-drained cleanup task registry.
    #[must_use]
    pub fn with_active_reset_tasks(
        mut self,
        active_reset_tasks: Arc<StdMutex<Vec<JoinHandle<()>>>>,
    ) -> Self {
        self.active_reset_tasks = Some(active_reset_tasks);
        self
    }

    #[must_use]
    pub fn with_check_interval(mut self, interval: Duration) -> Self {
        self.check_interval = interval.max(Duration::from_millis(10));
        self
    }

    #[must_use]
    pub fn with_node_health_timeout(mut self, timeout: Duration) -> Self {
        self.node_health_timeout = timeout.max(Duration::from_millis(10));
        self
    }

    /// Spawns the `AutoRebalancer` task on the current Tokio runtime.
    pub fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(self.run())
    }

    /// Runs the reactive + periodic circular rebalance loop until `shutdown_rx` signals `true`
    /// (or returns immediately if `rebalancer_mode != RebalancerMode::Auto`).
    pub async fn run(mut self) {
        if self.rebalancer_mode != RebalancerMode::Auto {
            tracing::info!(
                rebalancer_mode = ?self.rebalancer_mode,
                "auto_rebalancer disabled under manual mode (Cut #2); exiting immediately"
            );
            return;
        }

        tracing::info!(
            check_interval_secs = self.check_interval.as_secs(),
            "circular auto_rebalancer worker started"
        );

        let transition_notify = Arc::clone(&self.transition_notify);
        let mut interval = tokio::time::interval_at(
            Instant::now() + self.check_interval,
            self.check_interval,
        );
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            if is_shutdown_signaled(&self.shutdown_rx) {
                break;
            }

            // Register and enable notification waiter BEFORE querying node health so lifecycle
            // transitions firing mid-check cannot be missed before entering `select!`.
            let mut notified = Box::pin(transition_notify.notified());
            notified.as_mut().enable();

            self.check_and_rebalance_once().await;

            if is_shutdown_signaled(&self.shutdown_rx) {
                break;
            }

            tokio::select! {
                biased;
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || *self.shutdown_rx.borrow() {
                        break;
                    }
                }
                () = &mut notified => {}
                _ = interval.tick() => {}
            }
        }

        tracing::info!("circular auto_rebalancer worker stopped");
    }

    /// Executes a single unlocked pre-check followed (only if `< 25%`) by `rebalance_lock.write()`,
    /// a locked TOCTOU re-check, and reverse rebalancing (`Seller -> KagiDrop_LSP -> Buyer`).
    pub async fn check_and_rebalance_once(&mut self) {
        if is_shutdown_signaled(&self.shutdown_rx) {
            return;
        }

        let probe = tokio::select! {
            biased;
            changed = self.shutdown_rx.changed() => {
                if changed.is_err() || *self.shutdown_rx.borrow() {
                    return;
                }
                fetch_buyer_balance_summary(&self.fiber_gateway, self.node_health_timeout).await
            }
            res = fetch_buyer_balance_summary(&self.fiber_gateway, self.node_health_timeout) => res,
        };

        let BuyerBalanceProbe::Ready(summary) = probe else {
            return;
        };

        match compute_auto_rebalance_target(summary.local_base, summary.capacity_base) {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) => {
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::warn!(error = %safe_err, "auto_rebalancer target calculation failed");
                return;
            }
        }

        let write_guard = loop {
            if is_shutdown_signaled(&self.shutdown_rx) {
                return;
            }
            tokio::select! {
                biased;
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || *self.shutdown_rx.borrow() {
                        return;
                    }
                }
                guard = self.rebalance_lock.write() => break guard,
            }
        };

        if is_shutdown_signaled(&self.shutdown_rx) {
            return;
        }

        match run_guarded_reverse_rebalance_with_options(
            &write_guard,
            &self.fiber_gateway,
            &self.drop_repo,
            self.node_health_timeout,
            RebalanceTrigger::Auto,
            Some(&self.shutdown_rx),
            self.active_reset_tasks.as_ref(),
        )
        .await
        {
            Ok(RebalanceOutcome::Rebalanced { rebalanced_base, .. }) => {
                tracing::info!(
                    rebalanced_base,
                    "auto_rebalancer restored Buyer outbound liquidity to 60%"
                );
            }
            Ok(RebalanceOutcome::Skipped { reason, .. }) => {
                tracing::debug!(
                    reason,
                    "auto_rebalancer skipped after locked TOCTOU check"
                );
            }
            Err(err) => {
                let safe_err = redact_sensitive_text(&err.to_string());
                tracing::warn!(
                    error = %safe_err,
                    "auto_rebalancer reverse rebalance failed; will retry on next tick or transition"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zeroize::Zeroizing;

    use crate::domain::error::DomainError;
    use crate::domain::models::{
        ChannelBalance, DropId, DropRecord, DropStatus, HoldInvoiceCreated, HoldInvoiceParams,
        InvoiceState, NodeHealth, PaymentResult, TelemetryCounters,
    };
    use crate::domain::ports::CounterDelta;

    struct MockWorkerGateway {
        health: StdMutex<Vec<NodeHealth>>,
        health_delay: Duration,
        rebalance_calls: AtomicUsize,
        rebalance_target_sum: AtomicUsize,
        rebalance_err: StdMutex<Option<DomainError>>,
        on_health_notify_once: StdMutex<Option<Arc<Notify>>>,
    }

    impl MockWorkerGateway {
        fn new(buyer_online: bool, local: u64, capacity: u64) -> Self {
            let channels = if capacity > 0 {
                vec![ChannelBalance {
                    channel_id: "0x11".to_string(),
                    local_balance_base: local,
                    remote_balance_base: capacity.saturating_sub(local),
                    capacity_base: capacity,
                }]
            } else {
                Vec::new()
            };
            Self {
                health: StdMutex::new(vec![NodeHealth {
                    name: "Buyer".to_string(),
                    online: buyer_online,
                    channels,
                }]),
                health_delay: Duration::ZERO,
                rebalance_calls: AtomicUsize::new(0),
                rebalance_target_sum: AtomicUsize::new(0),
                rebalance_err: StdMutex::new(None),
                on_health_notify_once: StdMutex::new(None),
            }
        }
    }

    #[async_trait]
    impl FiberGateway for MockWorkerGateway {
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
            if let Some(notify) = self.on_health_notify_once.lock().unwrap().take() {
                notify.notify_one();
            }
            if !self.health_delay.is_zero() {
                tokio::time::sleep(self.health_delay).await;
            }
            self.health.lock().unwrap().clone()
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            self.rebalance_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.rebalance_err.lock().unwrap().clone() {
                return Err(err);
            }
            self.rebalance_target_sum
                .fetch_add(usize::try_from(amount_udt_base).unwrap_or(0), Ordering::SeqCst);
            let mut nodes = self.health.lock().unwrap();
            if let Some(ch) = nodes[0].channels.first_mut() {
                ch.local_balance_base += amount_udt_base;
                ch.remote_balance_base -= amount_udt_base;
            }
            Ok(())
        }
    }

    struct MockWorkerRepo {
        status_updates: StdMutex<Vec<(String, Option<i64>)>>,
    }

    impl MockWorkerRepo {
        fn new() -> Self {
            Self {
                status_updates: StdMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl DropRepository for MockWorkerRepo {
        async fn insert_drop(&self, _record: &DropRecord) -> Result<(), DomainError> {
            unreachable!()
        }
        async fn get_drop(&self, _drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
            unreachable!()
        }
        async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
            unreachable!()
        }
        async fn list_recent_drops(&self, _limit: usize) -> Result<Vec<DropRecord>, DomainError> {
            unreachable!()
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
            _updated_at: i64,
        ) -> Result<(), DomainError> {
            self.status_updates
                .lock()
                .unwrap()
                .push((status.to_string(), last_rebalance_unix));
            Ok(())
        }
        async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
            unreachable!()
        }
        async fn purge_expired_drops(&self, _cutoff: i64) -> Result<Vec<DropId>, DomainError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn manual_mode_exits_immediately_and_healthy_or_offline_never_acquires_write_lock() {
        let lock = Arc::new(RwLock::new(()));
        let notify = Arc::new(Notify::new());
        let (_tx, rx) = watch::channel(false);

        let gw_manual = Arc::new(MockWorkerGateway::new(true, 100, 1_000));
        let repo_manual = Arc::new(MockWorkerRepo::new());
        let worker_manual = AutoRebalancer::new(
            gw_manual.clone(),
            repo_manual.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Manual,
            rx.clone(),
        );
        tokio::time::timeout(Duration::from_millis(100), worker_manual.run())
            .await
            .expect("manual mode must exit immediately");
        assert_eq!(gw_manual.rebalance_calls.load(Ordering::SeqCst), 0);
        assert!(repo_manual.status_updates.lock().unwrap().is_empty());

        // Hold rebalance_lock.read() while checking healthy (25%) and offline nodes: must NOT block or touch SQLite
        let _read_guard = lock.read().await;
        let gw_healthy = Arc::new(MockWorkerGateway::new(true, 250, 1_000));
        let repo_healthy = Arc::new(MockWorkerRepo::new());
        let mut worker_healthy = AutoRebalancer::new(
            gw_healthy.clone(),
            repo_healthy.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx.clone(),
        );
        tokio::time::timeout(Duration::from_millis(100), worker_healthy.check_and_rebalance_once())
            .await
            .expect("healthy >= 25% must skip write lock");
        assert!(repo_healthy.status_updates.lock().unwrap().is_empty());

        let gw_offline = Arc::new(MockWorkerGateway::new(false, 0, 1_000));
        let mut worker_offline = AutoRebalancer::new(
            gw_offline,
            repo_healthy.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx,
        );
        tokio::time::timeout(Duration::from_millis(100), worker_offline.check_and_rebalance_once())
            .await
            .expect("offline buyer must skip write lock");
        assert!(repo_healthy.status_updates.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn toctou_double_check_skips_if_restored_while_waiting_and_shutdown_is_prompt() {
        let lock = Arc::new(RwLock::new(()));
        let notify = Arc::new(Notify::new());
        let (tx, rx) = watch::channel(false);

        let gw = Arc::new(MockWorkerGateway::new(true, 200, 1_000));
        let precheck_done = Arc::new(Notify::new());
        *gw.on_health_notify_once.lock().unwrap() = Some(Arc::clone(&precheck_done));
        let repo = Arc::new(MockWorkerRepo::new());

        let read_guard = lock.read().await;
        let mut worker = AutoRebalancer::new(
            gw.clone(),
            repo.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx.clone(),
        );
        let check_task = tokio::spawn(async move {
            worker.check_and_rebalance_once().await;
        });

        // Wait until unlocked pre-check finishes and worker is blocked on lock.write()
        precheck_done.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Simulate concurrent manual reset restoring Buyer outbound to 60% before dropping read_guard
        gw.health.lock().unwrap()[0].channels[0].local_balance_base = 600;
        drop(read_guard);

        check_task.await.unwrap();
        assert_eq!(gw.rebalance_calls.load(Ordering::SeqCst), 0);
        assert!(repo.status_updates.lock().unwrap().is_empty());

        // Start healthy (50%), let iteration 0 finish cleanly with 0 rebalances, then deplete < 25%
        // and verify reactive `transition_notify.notify_waiters()` wakes AutoRebalancer immediately.
        let health_seen = Arc::new(Notify::new());
        *gw.on_health_notify_once.lock().unwrap() = Some(Arc::clone(&health_seen));
        gw.health.lock().unwrap()[0].channels[0].local_balance_base = 500;
        let handle = AutoRebalancer::new(
            gw.clone(),
            repo.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx,
        )
        .with_check_interval(Duration::from_secs(60))
        .spawn();

        health_seen.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(gw.rebalance_calls.load(Ordering::SeqCst), 0);

        gw.health.lock().unwrap()[0].channels[0].local_balance_base = 200;
        notify.notify_waiters();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while gw.rebalance_calls.load(Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < deadline, "expected notify-driven auto rebalance");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(gw.health.lock().unwrap()[0].channels[0].local_balance_base, 600);
        assert_eq!(gw.rebalance_calls.load(Ordering::SeqCst), 1);

        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("auto_rebalancer must stop promptly on shutdown")
            .expect("auto_rebalancer join");
    }

    #[tokio::test]
    async fn interval_tick_error_recovery_and_shutdown_interrupt_hung_probe_and_lock() {
        let lock = Arc::new(RwLock::new(()));
        let notify = Arc::new(Notify::new());
        let (tx, rx) = watch::channel(false);

        // 1. Periodic interval.tick() without notify triggers rebalance, recovers from RPC failure on next tick
        let gw = Arc::new(MockWorkerGateway::new(true, 500, 1_000));
        let health_seen = Arc::new(Notify::new());
        *gw.on_health_notify_once.lock().unwrap() = Some(Arc::clone(&health_seen));
        *gw.rebalance_err.lock().unwrap() =
            Some(DomainError::UpstreamRpc("transient error".to_string()));
        let repo = Arc::new(MockWorkerRepo::new());

        let handle = AutoRebalancer::new(
            gw.clone(),
            repo.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx,
        )
        .with_check_interval(Duration::from_millis(25))
        .spawn();

        health_seen.notified().await;
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert_eq!(gw.rebalance_calls.load(Ordering::SeqCst), 0);

        // Drop Buyer < 25% WITHOUT calling notify.notify_waiters(); first interval tick hits RPC err, next succeeds
        gw.health.lock().unwrap()[0].channels[0].local_balance_base = 200;
        let err_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while gw.rebalance_calls.load(Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < err_deadline);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        *gw.rebalance_err.lock().unwrap() = None;

        let ok_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while gw.health.lock().unwrap()[0].channels[0].local_balance_base != 600 {
            assert!(tokio::time::Instant::now() < ok_deadline);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(gw.rebalance_calls.load(Ordering::SeqCst) >= 2);
        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_millis(300), handle)
            .await
            .unwrap()
            .unwrap();

        // 2. Shutdown interrupts a hung node_health() probe immediately (< 250ms despite 5s delay)
        let (tx_hung, rx_hung) = watch::channel(false);
        let mut gw_hung = MockWorkerGateway::new(true, 200, 1_000);
        gw_hung.health_delay = Duration::from_secs(5);
        let probe_started = Arc::new(Notify::new());
        *gw_hung.on_health_notify_once.lock().unwrap() = Some(Arc::clone(&probe_started));
        let gw_hung = Arc::new(gw_hung);

        let hung_handle = AutoRebalancer::new(
            gw_hung.clone(),
            repo.clone(),
            Arc::clone(&lock),
            Arc::clone(&notify),
            RebalancerMode::Auto,
            rx_hung,
        )
        .with_node_health_timeout(Duration::from_secs(5))
        .spawn();

        probe_started.notified().await;
        let _ = tx_hung.send(true);
        tokio::time::timeout(Duration::from_millis(250), hung_handle)
            .await
            .expect("shutdown must interrupt hung node_health probe promptly")
            .expect("hung join");
        assert_eq!(gw_hung.rebalance_calls.load(Ordering::SeqCst), 0);

        // 3. Shutdown interrupts blocked rebalance_lock.write() wait immediately (< 250ms)
        let (tx_lock, rx_lock) = watch::channel(false);
        let gw_lock = Arc::new(MockWorkerGateway::new(true, 200, 1_000));
        let precheck_done = Arc::new(Notify::new());
        *gw_lock.on_health_notify_once.lock().unwrap() = Some(Arc::clone(&precheck_done));
        let _held_read = lock.read().await;
        let lock_handle = AutoRebalancer::new(
            gw_lock.clone(),
            repo,
            Arc::clone(&lock),
            notify,
            RebalancerMode::Auto,
            rx_lock,
        )
        .spawn();
        precheck_done.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = tx_lock.send(true);
        tokio::time::timeout(Duration::from_millis(250), lock_handle)
            .await
            .expect("shutdown must interrupt rebalance_lock.write wait promptly")
            .expect("lock join");
        assert_eq!(gw_lock.rebalance_calls.load(Ordering::SeqCst), 0);
    }
}
