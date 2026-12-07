mod common;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock};
use tower::ServiceExt;
use zeroize::Zeroizing;

use common::{
    INITIAL_DIRECTIONAL_UDT_BASE, MockFiberTrio, SharedBufferMakeWriter, TempDirGuard,
    channel_local_balance, current_unix_secs, direct_list_channels, ensure_global_tracing_noop,
    expected_fee_base, make_sample_png_bytes, next_sse_frame, read_http_json, test_signing_key,
};
use kagidrop_api::adapters::http::{build_router_with_drop_service, build_router_with_storage};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::drop_service::{CreateDropInput, DropService};
use kagidrop_api::application::state_coordinator::DropStateCoordinator;
use kagidrop_api::domain::attest::{AttestInput, attest_and_encrypt};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus, HoldInvoiceCreated,
    HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult, UdtTypeScript,
};
use kagidrop_api::domain::ports::{DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::settlement_watcher::SettlementWatcher;

fn default_udt_script() -> UdtTypeScript {
    UdtTypeScript {
        code_hash: format!("0x{}", "ab".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x01020304".to_string(),
    }
}

fn build_test_config(
    base_dir: &Path,
    buyer_url: &str,
    lsp_url: &str,
    seller_url: &str,
    udt: &UdtTypeScript,
    overrides: &[(&str, &str)],
) -> Arc<AppConfig> {
    let pubkey_hex = hex::encode(test_signing_key().verifying_key().to_bytes());
    let mut vars = HashMap::new();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string());
    vars.insert(
        "WORKER_ED25519_PRIVKEY".to_string(),
        EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
    );
    vars.insert("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), pubkey_hex);
    vars.insert("STORAGE_BACKEND".to_string(), "local".to_string());
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        base_dir.join("blobs").to_string_lossy().to_string(),
    );
    vars.insert(
        "DATABASE_URL".to_string(),
        format!(
            "sqlite://{}",
            base_dir.join("kagidrop.db").to_string_lossy().replace('\\', "/")
        ),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), buyer_url.to_string());
    vars.insert("FNN_LSP_RPC_URL".to_string(), lsp_url.to_string());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), seller_url.to_string());
    vars.insert(
        "UDT_TYPE_SCRIPT_JSON".to_string(),
        serde_json::to_string(udt).expect("udt json"),
    );
    vars.insert("ENABLE_HOLD_INVOICE_REISSUE".to_string(), "false".to_string());
    vars.insert("BLOB_TTL_SECS".to_string(), "3600".to_string());
    vars.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "120".to_string());
    vars.insert("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "40".to_string());
    for (k, v) in overrides {
        vars.insert((*k).to_string(), (*v).to_string());
    }
    Arc::new(AppConfig::from_map(&vars).expect("valid test config"))
}

fn make_drop_record(
    status: DropStatus,
    is_demo: bool,
    net_udt_base: u64,
    created_at: i64,
    expiry_unix: i64,
) -> (DropRecord, Zeroizing<[u8; 32]>, String) {
    let drop_id = DropId::new();
    let attest = attest_and_encrypt(
        AttestInput {
            drop_id: drop_id.clone(),
            filename: "story42-deliverable.png".to_string(),
            plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
            net_udt_base,
            expiry_unix,
        },
        &test_signing_key(),
    )
    .expect("attest_and_encrypt");

    let settled_preimage_hex = if status == DropStatus::Settled {
        Some(hex::encode(*attest.preimage_k))
    } else {
        None
    };

    let seller_token = (*attest.seller_token).clone();
    let record = DropRecord {
        drop_id: drop_id.clone(),
        is_demo,
        status,
        payment_hash: attest.manifest.payment_hash.clone(),
        hold_invoice: format!("fib1hold_{}", drop_id.as_str()),
        seller_token_hash: attest.seller_token_hash_hex,
        net_udt_base: attest.pricing.net_udt_base.to_string(),
        fee_base: attest.pricing.fee_base.to_string(),
        buyer_total_base: attest.pricing.buyer_total_base.to_string(),
        manifest_json: attest.manifest_json,
        preview_object_key: format!("drops/{}/preview.webp", drop_id.as_str()),
        preview_content_type: "image/webp".to_string(),
        ciphertext_object_key: format!("drops/{}/ciphertext.bin", drop_id.as_str()),
        settled_preimage_hex,
        expiry_unix,
        created_at,
        updated_at: created_at,
    };

    (record, attest.preimage_k, seller_token)
}

// =============================================================================
// Scripted Mock Gateway for Transient Retry & Panic RAII Tests
// =============================================================================

#[derive(Default)]
struct ScriptedTimeoutGateway {
    invoice_queues: Mutex<HashMap<String, VecDeque<Result<InvoiceState, DomainError>>>>,
    default_invoice: Mutex<Option<InvoiceState>>,
    cancel_results: Mutex<VecDeque<Result<(), DomainError>>>,
    cancel_calls: Mutex<Vec<String>>,
    settle_calls: Mutex<Vec<String>>,
    send_payment_results: Mutex<VecDeque<Result<PaymentResult, DomainError>>>,
    buyer_get_payment_results: Mutex<HashMap<String, Result<PaymentResult, DomainError>>>,
    cancel_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    send_payment_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    panic_on_first_cancel: AtomicBool,
    panic_on_send_payment_before_lock: AtomicBool,
    panic_on_send_payment_after_lock: Mutex<Option<String>>,
    cancel_invocation_count: AtomicUsize,
}

impl ScriptedTimeoutGateway {
    fn set_invoice_sequence(
        &self,
        payment_hash: &str,
        seq: Vec<Result<InvoiceState, DomainError>>,
    ) {
        self.invoice_queues
            .lock()
            .unwrap()
            .insert(payment_hash.to_string(), VecDeque::from(seq));
    }

    fn push_cancel_result(&self, res: Result<(), DomainError>) {
        self.cancel_results.lock().unwrap().push_back(res);
    }

    fn push_send_payment_result(&self, res: Result<PaymentResult, DomainError>) {
        self.send_payment_results.lock().unwrap().push_back(res);
    }

    fn set_cancel_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.cancel_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_cancel_gate(&self) {
        *self.cancel_gate.lock().unwrap() = None;
    }

    fn set_send_payment_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.send_payment_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_send_payment_gate(&self) {
        *self.send_payment_gate.lock().unwrap() = None;
    }
}

#[async_trait]
impl FiberGateway for ScriptedTimeoutGateway {
    async fn seller_new_hold_invoice(
        &self,
        params: HoldInvoiceParams,
    ) -> Result<HoldInvoiceCreated, DomainError> {
        Ok(HoldInvoiceCreated {
            hold_invoice: format!("fib1hold_{}", &params.payment_hash_hex[..12]),
        })
    }

    async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
        let mut map = self.invoice_queues.lock().unwrap();
        if let Some(q) = map.get_mut(payment_hash_hex) {
            if q.len() > 1 {
                return q.pop_front().unwrap();
            }
            if let Some(front) = q.front() {
                return front.clone();
            }
        }
        Ok(self
            .default_invoice
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(InvoiceState {
                status: FiberInvoiceStatus::Open,
                tlc_expiry_unix: None,
            }))
    }

    async fn seller_settle_invoice(
        &self,
        payment_hash_hex: &str,
        _preimage: &Zeroizing<[u8; 32]>,
    ) -> Result<(), DomainError> {
        self.settle_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
        Ok(())
    }

    async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
        let count = self.cancel_invocation_count.fetch_add(1, Ordering::SeqCst);
        self.cancel_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
        if count == 0 && self.panic_on_first_cancel.load(Ordering::SeqCst) {
            panic!("simulated panic during demo-timeout cancel_invoice");
        }
        let gate = self.cancel_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        if let Some(res) = self.cancel_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(())
    }

    async fn buyer_send_payment(
        &self,
        _invoice: &str,
        _max_fee_amount: u64,
        _max_fee_rate: u64,
    ) -> Result<PaymentResult, DomainError> {
        let gate = self.send_payment_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        if self.panic_on_send_payment_before_lock.swap(false, Ordering::SeqCst) {
            panic!("simulated panic in buyer_send_payment before locking TLC");
        }
        let ph_opt = self.panic_on_send_payment_after_lock.lock().unwrap().take();
        if let Some(ph) = ph_opt {
            self.set_invoice_sequence(
                &ph,
                vec![Ok(InvoiceState {
                    status: FiberInvoiceStatus::Received,
                    tlc_expiry_unix: Some(current_unix_secs() + 3_600),
                })],
            );
            panic!("simulated panic in buyer_send_payment after locking TLC");
        }
        if let Some(res) = self.send_payment_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: Some(150_000),
            payment_preimage_hex: None,
        })
    }

    async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
        if let Some(res) = self
            .buyer_get_payment_results
            .lock()
            .unwrap()
            .get(payment_hash_hex)
            .cloned()
        {
            return res;
        }
        Err(DomainError::UpstreamRpc(
            "[fnn-buyer] RPC 'get_payment' error: {\"code\":-32004,\"message\":\"payment not found\"}"
                .to_string(),
        ))
    }

    async fn node_health(&self) -> Vec<NodeHealth> {
        Vec::new()
    }

    async fn execute_reverse_rebalance(&self, _amount_udt_base: u64) -> Result<(), DomainError> {
        Ok(())
    }
}

// =============================================================================
// Tests
// =============================================================================

#[tokio::test]
async fn settlement_watcher_reconciles_expired_with_transient_retries_open_expiry_and_100pct_udt_restore()
{
    // Part A: Scripted retry & counter semantics for Open expiry and FiberInvoiceStatus::Expired
    //         transient transport/timeout retry vs non-transient RPC business error.
    {
        let tmp = TempDirGuard::new("story42_watcher_retry");
        let udt = default_udt_script();
        let cfg = build_test_config(
            tmp.path(),
            "http://127.0.0.1:18227",
            "http://127.0.0.1:18228",
            "http://127.0.0.1:18229",
            &udt,
            &[("SETTLE_SAFETY_MARGIN_SECS", "300")],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let vault = Arc::new(RamPreimageVault::new());
        let gw = Arc::new(ScriptedTimeoutGateway::default());
        let coordinator = Arc::new(DropStateCoordinator::new(
            repo.clone(),
            vault.clone(),
            false,
        ));
        let watcher = SettlementWatcher::new(
            Arc::clone(&cfg),
            repo.clone(),
            gw.clone(),
            vault.clone(),
            Arc::clone(&coordinator),
        );

        let now = 1_800_000_000i64;

        // 1. Open past expiry_unix -> Pending -> Expired, cancels invoice, purges K,
        //    emits SSE Expired, does NOT increment auto_refunds_count.
        let (rec_open, k_open, _) =
            make_drop_record(DropStatus::Pending, false, 10_000_000, now - 4_000, now - 1);
        repo.insert_drop(&rec_open).await.unwrap();
        vault.insert(&rec_open.drop_id, k_open).await;
        gw.set_invoice_sequence(
            &rec_open.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Open,
                tlc_expiry_unix: None,
            })],
        );
        let mut sse_open = coordinator.subscribe(&rec_open.drop_id).await;
        watcher.tick_once(now).await.unwrap();

        let after_open = repo.get_drop(&rec_open.drop_id).await.unwrap().unwrap();
        assert_eq!(after_open.status, DropStatus::Expired);
        assert!(vault.get(&rec_open.drop_id).await.is_none());
        assert_eq!(sse_open.try_recv().unwrap().status, DropStatus::Expired);
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            0
        );
        assert_eq!(
            gw.cancel_calls.lock().unwrap().as_slice(),
            std::slice::from_ref(&rec_open.payment_hash)
        );

        // 2. Held + FiberInvoiceStatus::Expired with transient RPC transport error on tick 1
        //    must NOT prematurely finalize SQLite to Expired; tick 2 retries cancel_invoice and
        //    finalizes Held -> Expired with +1 auto_refunds_count and SSE Expired.
        let (rec_held_retry, k_hr, _) =
            make_drop_record(DropStatus::Held, false, 10_000_000, now - 4_000, now - 1);
        repo.insert_drop(&rec_held_retry).await.unwrap();
        vault.insert(&rec_held_retry.drop_id, k_hr).await;
        gw.set_invoice_sequence(
            &rec_held_retry.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Expired,
                tlc_expiry_unix: None,
            })],
        );
        gw.push_cancel_result(Err(DomainError::UpstreamRpc(
            "[fnn-seller] RPC 'cancel_invoice' transport error: connection reset".to_string(),
        )));
        let mut sse_held = coordinator.subscribe(&rec_held_retry.drop_id).await;

        watcher.tick_once(now).await.unwrap();
        assert_eq!(
            repo.get_drop(&rec_held_retry.drop_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DropStatus::Held,
            "transient transport error during Expired cancel_invoice must leave drop Held for retry"
        );
        assert!(vault.get(&rec_held_retry.drop_id).await.is_some());
        assert!(sse_held.try_recv().is_err());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            0
        );

        watcher.tick_once(now + 1).await.unwrap();
        assert_eq!(
            repo.get_drop(&rec_held_retry.drop_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DropStatus::Expired
        );
        assert!(vault.get(&rec_held_retry.drop_id).await.is_none());
        assert_eq!(sse_held.try_recv().unwrap().status, DropStatus::Expired);
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            1
        );

        // 3. Held + FiberInvoiceStatus::Expired where cancel_invoice returns a non-transient
        //    already-expired JSON-RPC business error allows transition to Expired + AutoRefund.
        let (rec_biz_err, k_be, _) =
            make_drop_record(DropStatus::Held, false, 10_000_000, now - 4_000, now - 1);
        repo.insert_drop(&rec_biz_err).await.unwrap();
        vault.insert(&rec_biz_err.drop_id, k_be).await;
        gw.set_invoice_sequence(
            &rec_biz_err.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Expired,
                tlc_expiry_unix: None,
            })],
        );
        gw.push_cancel_result(Err(DomainError::UpstreamRpc(
            "[fnn-seller] RPC 'cancel_invoice' error: {\"code\":-32005,\"message\":\"invoice already expired\"}"
                .to_string(),
        )));

        watcher.tick_once(now + 2).await.unwrap();
        assert_eq!(
            repo.get_drop(&rec_biz_err.drop_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DropStatus::Expired
        );
        assert!(vault.get(&rec_biz_err.drop_id).await.is_none());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            2
        );

        // 4. Received TLC breaching `now_unix + SETTLE_SAFETY_MARGIN_SECS >= tlc_expiry_unix`
        //    (before expiry_unix) transitions to Cancelled + AutoRefund, while `withhold_settle = true`
        //    preserves Held without settling or cancelling (`story_3_3` invariant).
        let (rec_cutoff, k_cut, _) =
            make_drop_record(DropStatus::Pending, false, 10_000_000, now, now + 3_600);
        let (rec_wh, k_wh, _) =
            make_drop_record(DropStatus::Pending, false, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_cutoff).await.unwrap();
        repo.insert_drop(&rec_wh).await.unwrap();
        vault.insert(&rec_cutoff.drop_id, k_cut).await;
        vault.insert(&rec_wh.drop_id, k_wh).await;
        vault.set_withhold_settle(&rec_wh.drop_id, true).await;

        gw.set_invoice_sequence(
            &rec_cutoff.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 300),
            })],
        );
        gw.set_invoice_sequence(
            &rec_wh.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 100),
            })],
        );

        let mut sse_cut = coordinator.subscribe(&rec_cutoff.drop_id).await;
        watcher.tick_once(now).await.unwrap();

        assert_eq!(
            repo.get_drop(&rec_cutoff.drop_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DropStatus::Cancelled
        );
        assert!(vault.get(&rec_cutoff.drop_id).await.is_none());
        assert_eq!(sse_cut.try_recv().unwrap().status, DropStatus::Held);
        assert_eq!(sse_cut.try_recv().unwrap().status, DropStatus::Cancelled);
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            3
        );
        assert_eq!(
            repo.get_drop(&rec_wh.drop_id).await.unwrap().unwrap().status,
            DropStatus::Held
        );
        assert!(vault.get(&rec_wh.drop_id).await.is_some());
        assert!(gw.settle_calls.lock().unwrap().is_empty());

        // 5. Held + FiberInvoiceStatus::Expired where seller_cancel_invoice hangs past 3s SLA:
        //    tick 1 must leave SQLite Held (`auto_refunds_count` unchanged, K intact), and
        //    tick 2 retries cancel_invoice and commits Expired + AutoRefund.
        let (rec_held_to, k_hto, _) =
            make_drop_record(DropStatus::Held, false, 10_000_000, now - 4_000, now - 1);
        repo.insert_drop(&rec_held_to).await.unwrap();
        vault.insert(&rec_held_to.drop_id, k_hto).await;
        gw.set_invoice_sequence(
            &rec_held_to.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Expired,
                tlc_expiry_unix: None,
            })],
        );
        let entered_to = Arc::new(Notify::new());
        let never_to = Arc::new(Notify::new());
        gw.set_cancel_gate(Arc::clone(&entered_to), Arc::clone(&never_to));

        // Do not use tokio::time::pause() with a live sqlx::SqlitePool; let SETTLE_SLA_DURATION
        // (3s) time out against real wall clock cleanly.
        watcher.tick_once(now + 3).await.unwrap();
        gw.clear_cancel_gate();

        assert_eq!(
            repo.get_drop(&rec_held_to.drop_id).await.unwrap().unwrap().status,
            DropStatus::Held,
            "3s cancel_invoice SLA timeout on Held+Expired must keep Held for retry"
        );
        assert!(vault.get(&rec_held_to.drop_id).await.is_some());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            3
        );

        watcher.tick_once(now + 4).await.unwrap();
        assert_eq!(
            repo.get_drop(&rec_held_to.drop_id).await.unwrap().unwrap().status,
            DropStatus::Expired
        );
        assert!(vault.get(&rec_held_to.drop_id).await.is_none());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            4
        );
    }

    // Part B: End-to-end against MockFiberTrio proving `now_unix >= expiry_unix` on a `Received`
    //         (`Held`) invoice actively cancels on Seller fnn, purges K, increments
    //         `auto_refunds_count` once, broadcasts SSE within <= 3s, and restores 100% of locked
    //         Buyer UDT in `list_channels`.
    {
        let tmp = TempDirGuard::new("story42_watcher_trio");
        let udt = default_udt_script();
        let trio = MockFiberTrio::spawn(udt.clone()).await;
        trio.state
            .lock()
            .unwrap()
            .set_tlc_expiry_offset_secs(3_600);

        let cfg = build_test_config(
            tmp.path(),
            &trio.buyer_url,
            &trio.lsp_url,
            &trio.seller_url,
            &udt,
            &[
                ("DEFAULT_INVOICE_EXPIRY_SECS", "10"),
                ("SETTLE_SAFETY_MARGIN_SECS", "4"),
            ],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        local_store.ensure_root_dir().await.unwrap();
        let vault = Arc::new(RamPreimageVault::new());
        let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
        let coordinator = Arc::new(DropStateCoordinator::new(
            repo.clone(),
            vault.clone(),
            false,
        ));
        let drop_service = Arc::new(DropService::new_with_coordinator(
            Arc::clone(&cfg),
            local_store.clone(),
            repo.clone(),
            Arc::clone(&gw),
            vault.clone(),
            Arc::clone(&coordinator),
        ));
        let watcher = SettlementWatcher::new(
            Arc::clone(&cfg),
            repo.clone(),
            Arc::clone(&gw),
            vault.clone(),
            Arc::clone(&coordinator),
        )
        .with_poll_interval(Duration::from_millis(50));

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let pre_buyer = direct_list_channels(&http, &trio.buyer_url).await;
        let initial_buyer_local = channel_local_balance(&pre_buyer[0]);
        assert_eq!(initial_buyer_local, INITIAL_DIRECTIONAL_UDT_BASE);

        let permit = drop_service.try_acquire_attestation_permit().unwrap();
        let created = drop_service
            .create_drop_with_permit(
                permit,
                CreateDropInput {
                    filename: "expiry-refund.png".to_string(),
                    plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                    net_udt_base: 50_000_000,
                    is_demo: false,
                },
            )
            .await
            .unwrap();

        let mut sse_rx = coordinator.subscribe(&created.drop_id).await;

        // Simulate external Buyer payment locking a real TLC on MockFiberTrio.
        let fee_base = expected_fee_base(50_000_000);
        let pay_res = gw
            .buyer_send_payment(&created.hold_invoice, fee_base + 1_000, 16)
            .await
            .unwrap();
        assert_eq!(pay_res.status, FiberPaymentStatus::Inflight);

        let mid_buyer = direct_list_channels(&http, &trio.buyer_url).await;
        assert_eq!(
            channel_local_balance(&mid_buyer[0]),
            initial_buyer_local - (50_000_000 + fee_base)
        );
        assert_eq!(mid_buyer[0]["pending_tlcs"].as_array().unwrap().len(), 1);

        // Tick at `created.expires_at` (`now_unix >= expiry_unix`) while `Received` TLC exists.
        let start = Instant::now();
        watcher.tick_once(created.expires_at).await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));

        let after = repo.get_drop(&created.drop_id).await.unwrap().unwrap();
        assert_eq!(after.status, DropStatus::Expired);
        assert!(vault.get(&created.drop_id).await.is_none());
        assert_eq!(sse_rx.try_recv().unwrap().status, DropStatus::Held);
        assert_eq!(sse_rx.try_recv().unwrap().status, DropStatus::Expired);
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            1
        );

        let post_buyer = direct_list_channels(&http, &trio.buyer_url).await;
        assert_eq!(channel_local_balance(&post_buyer[0]), initial_buyer_local);
        assert!(post_buyer[0]["pending_tlcs"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn demo_timeout_enforces_403_production_isolation_404_409_rate_limit_and_502_cleanup() {
    let tmp = TempDirGuard::new("story42_demo_timeout_errors");
    let udt = default_udt_script();
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18228",
        "http://127.0.0.1:18229",
        &udt,
        &[
            ("RATE_LIMIT_DEMO_PAY_PER_MIN", "60"),
            ("RATE_LIMIT_DEMO_PAY_BURST", "20"),
            ("SETTLE_SAFETY_MARGIN_SECS", "300"),
            ("BLOB_TTL_SECS", "600"),
        ],
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedTimeoutGateway::default());

    // 1. 503 when DropService is unwired.
    let unwired_app = build_router_with_storage(Arc::clone(&cfg), store.clone(), repo.clone());
    let resp_503 = unwired_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/drops/kd_01J00000000000000000000000/demo-timeout")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st_503, _, json_503) = read_http_json(resp_503).await;
    assert_eq!(st_503, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json_503["error"]["code"], "SERVICE_UNAVAILABLE");

    let drop_service = Arc::new(
        DropService::new(
            Arc::clone(&cfg),
            store.clone(),
            repo.clone(),
            gw.clone(),
            vault.clone(),
        )
        .with_demo_timeout_hold_duration(Duration::from_millis(50)),
    );
    let coordinator = Arc::clone(drop_service.state_coordinator());
    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        store.clone(),
        repo.clone(),
        Arc::clone(&drop_service),
    );

    let now = current_unix_secs();

    // 2. 404 on malformed ID, unknown ID, and TTL-expired drop.
    for bad_id in ["not-valid", "kd_01J00000000000000000000000"] {
        let (st, _, body) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{bad_id}/demo-timeout"))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "NOT_FOUND");
    }

    let (rec_ttl, _, _) =
        make_drop_record(DropStatus::Pending, true, 10_000_000, now - 700, now + 3_600);
    repo.insert_drop(&rec_ttl).await.unwrap();
    let (st_ttl, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_ttl.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ttl, StatusCode::NOT_FOUND);

    // 3. Strict immediate HTTP 403 FORBIDDEN on production drop (`is_demo == false`),
    //    even while per-drop lifecycle_lock is held (proving no 409 lock leak).
    let (rec_prod, k_prod, _) =
        make_drop_record(DropStatus::Pending, false, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_prod).await.unwrap();
    vault.insert(&rec_prod.drop_id, k_prod).await;
    let _held_prod_lock = coordinator.acquire_lifecycle_lock(&rec_prod.drop_id).await;
    let (st_403, _, json_403) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_prod.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_403, StatusCode::FORBIDDEN);
    assert_eq!(json_403["error"]["code"], "FORBIDDEN");
    assert!(!vault.is_withhold_settle(&rec_prod.drop_id).await);
    assert!(vault.get(&rec_prod.drop_id).await.is_some());
    drop(_held_prod_lock);

    // 4. 409 STATE_CONFLICT for every non-Pending status (`Held`, `Settled`, `Cancelled`, `Expired`)
    //    and for expired / within-safety-margin Pending drops.
    for status in [
        DropStatus::Held,
        DropStatus::Settled,
        DropStatus::Cancelled,
        DropStatus::Expired,
    ] {
        let (rec, _, _) = make_drop_record(status, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec).await.unwrap();
        let (st, _, body) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "STATE_CONFLICT");
    }

    let (rec_cutoff, _, _) =
        make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 200);
    repo.insert_drop(&rec_cutoff).await.unwrap();
    let (st_cutoff, _, json_cutoff) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_cutoff.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_cutoff, StatusCode::CONFLICT);
    assert_eq!(json_cutoff["error"]["code"], "STATE_CONFLICT");

    // 5. 400 / 413 body checks + 502 initial send_payment failure cleanly resets `withhold_settle`
    //    and keeps `K` and `Pending` status intact for retry.
    let (rec_fail, k_fail, _) =
        make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_fail).await.unwrap();
    vault.insert(&rec_fail.drop_id, k_fail).await;

    let (st_bad_body, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_fail.drop_id))
                    .body(Body::from("[1]"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_bad_body, StatusCode::BAD_REQUEST);

    let (st_big_body, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_fail.drop_id))
                    .body(Body::from(vec![b' '; 4 * 1024 + 8]))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_big_body, StatusCode::PAYLOAD_TOO_LARGE);

    gw.push_send_payment_result(Err(DomainError::UpstreamRpc(
        "[fnn-buyer] RPC 'send_payment' transport error: connection refused".to_string(),
    )));
    let (st_502, _, json_502) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_fail.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_502, StatusCode::BAD_GATEWAY);
    assert_eq!(json_502["error"]["code"], "FIBER_RPC_ERROR");
    assert!(!vault.is_withhold_settle(&rec_fail.drop_id).await);
    assert!(vault.get(&rec_fail.drop_id).await.is_some());
    assert_eq!(
        repo.get_drop(&rec_fail.drop_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        DropStatus::Pending
    );

    // 6. Rate limiting (`429 RATE_LIMITED` + `Retry-After`) verified on burst exhaustion.
    let mut saw_429 = false;
    for _ in 0..25 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", rec_fail.drop_id))
                    .header("x-forwarded-for", "203.0.113.42")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(resp.headers().contains_key(header::RETRY_AFTER));
            let (_, _, body) = read_http_json(resp).await;
            assert_eq!(body["error"]["code"], "RATE_LIMITED");
            saw_429 = true;
            break;
        }
    }
    assert!(saw_429, "expected demo-timeout rate limiter to emit 429");
}

#[tokio::test]
async fn demo_timeout_end_to_end_sse_single_flight_rebalance_guard_zero_leak_and_100pct_udt_restore()
{
    let tmp = TempDirGuard::new("story42_demo_timeout_e2e");
    let udt = default_udt_script();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    trio.state
        .lock()
        .unwrap()
        .set_tlc_expiry_offset_secs(3_600);

    let cfg = build_test_config(
        tmp.path(),
        &trio.buyer_url,
        &trio.lsp_url,
        &trio.seller_url,
        &udt,
        &[
            ("DEFAULT_INVOICE_EXPIRY_SECS", "120"),
            ("SETTLE_SAFETY_MARGIN_SECS", "30"),
        ],
    );

    ensure_global_tracing_noop();
    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let _log_guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo.clone(),
        vault.clone(),
        false,
    ));
    let rebalance_lock = Arc::new(RwLock::new(()));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&cfg),
            local_store.clone(),
            repo.clone(),
            Arc::clone(&gw),
            vault.clone(),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock))
        .with_demo_timeout_hold_duration(Duration::from_millis(250)),
    );
    let watcher = SettlementWatcher::new(
        Arc::clone(&cfg),
        repo.clone(),
        Arc::clone(&gw),
        vault.clone(),
        Arc::clone(&coordinator),
    )
    .with_poll_interval(Duration::from_millis(50));

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let watcher_handle = watcher.spawn(shutdown_rx.clone());

    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        local_store,
        repo.clone(),
        Arc::clone(&drop_service),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{addr}");

    let pre_buyer = direct_list_channels(&http, &trio.buyer_url).await;
    let initial_buyer_local = channel_local_balance(&pre_buyer[0]);
    assert_eq!(initial_buyer_local, INITIAL_DIRECTIONAL_UDT_BASE);

    let permit = drop_service.try_acquire_attestation_permit().unwrap();
    let created = drop_service
        .create_drop_with_permit(
            permit,
            CreateDropInput {
                filename: "judge-timeout.png".to_string(),
                plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                net_udt_base: 80_000_000,
                is_demo: true,
            },
        )
        .await
        .unwrap();
    let secret_k_bytes = vault.get(&created.drop_id).await.unwrap();
    let secret_k_hex = hex::encode(*secret_k_bytes);
    let secret_salt = (*created.salt_b64url).clone();
    let secret_seller_token = (*created.seller_token).clone();

    let mut sse_resp = http
        .get(format!("{base_url}/api/drops/{}/events", created.drop_id))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_buf = String::new();
    let first_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .expect("initial SSE snapshot");
    assert_eq!(first_frame.event, "status");
    let first_json: Value = serde_json::from_str(&first_frame.data).unwrap();
    assert_eq!(first_json["status"], "Pending");

    // Trigger POST /api/drops/{id}/demo-timeout -> HTTP 202 {"status": "SimulatingTimeout"} + headers.
    let timeout_resp = http
        .post(format!(
            "{base_url}/api/drops/{}/demo-timeout",
            created.drop_id
        ))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(timeout_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(
        timeout_resp.headers().get(header::CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    assert_eq!(
        timeout_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS),
        Some(&HeaderValue::from_static("nosniff"))
    );
    let timeout_json: Value = timeout_resp.json().await.unwrap();
    assert_eq!(timeout_json, json!({ "status": "SimulatingTimeout" }));

    // While simulation is active, AutoRebalancer `try_write()` cannot mutate channels, AND
    // concurrent `demo-pay` and duplicate `demo-timeout` are rejected with HTTP 409!
    assert!(
        rebalance_lock.try_write().is_err(),
        "rebalance_lock.read() must block AutoRebalancer during active demo-timeout simulation"
    );
    let concurrent_pay = http
        .post(format!("{base_url}/api/drops/{}/demo-pay", created.drop_id))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(concurrent_pay.status(), StatusCode::CONFLICT);
    let concurrent_timeout = http
        .post(format!(
            "{base_url}/api/drops/{}/demo-timeout",
            created.drop_id
        ))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(concurrent_timeout.status(), StatusCode::CONFLICT);

    // Observe SSE Pending -> Held -> Cancelled within <= 3s.
    let held_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
        .await
        .expect("SSE Held transition");
    assert_eq!(held_frame.event, "status");
    let held_json: Value = serde_json::from_str(&held_frame.data).unwrap();
    assert_eq!(held_json["status"], "Held");
    assert!(held_json["preimage_hex"].is_null());

    // Confirm TLC is genuinely locked in Buyer channel while Held, and settle_invoice was NOT called.
    let held_buyer = direct_list_channels(&http, &trio.buyer_url).await;
    assert!(channel_local_balance(&held_buyer[0]) < initial_buyer_local);
    assert_eq!(held_buyer[0]["pending_tlcs"].as_array().unwrap().len(), 1);

    let cancelled_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
        .await
        .expect("SSE Cancelled transition");
    assert_eq!(cancelled_frame.event, "status");
    let cancelled_json: Value = serde_json::from_str(&cancelled_frame.data).unwrap();
    assert_eq!(cancelled_json["status"], "Cancelled");
    assert!(cancelled_json["preimage_hex"].is_null());

    // Wait briefly for post-commit guard disarm & rebalance_lock release.
    let release_deadline = Instant::now() + Duration::from_secs(2);
    while rebalance_lock.try_write().is_err() {
        assert!(
            Instant::now() < release_deadline,
            "rebalance_lock.read() remained held after demo-timeout completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Verify SQLite final state, telemetry counter, PreimageVault purge, and 100% Buyer UDT restoration.
    let final_rec = repo.get_drop(&created.drop_id).await.unwrap().unwrap();
    assert_eq!(final_rec.status, DropStatus::Cancelled);
    assert!(final_rec.settled_preimage_hex.is_none());
    assert!(vault.get(&created.drop_id).await.is_none());
    assert!(!vault.is_withhold_settle(&created.drop_id).await);

    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.auto_refunds_count, 1);
    assert_eq!(counters.settled_drops_count, 0);

    {
        let trio_guard = trio.state.lock().unwrap();
        assert!(trio_guard.captured_settle.is_empty());
        assert_eq!(trio_guard.captured_cancel.len(), 1);
    }

    let post_buyer = direct_list_channels(&http, &trio.buyer_url).await;
    assert_eq!(channel_local_balance(&post_buyer[0]), initial_buyer_local);
    assert!(post_buyer[0]["pending_tlcs"].as_array().unwrap().is_empty());

    // Verify zero-leak logging (`K`, `#s`, and `seller_token` never appear in tracing output).
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).to_string();
    assert!(!logs.trim().is_empty(), "tracing log buffer must capture JSON events");
    assert!(
        logs.contains(created.drop_id.as_str()),
        "expected drop_id in captured tracing logs: {logs}"
    );
    assert!(!logs.contains(&secret_k_hex));
    assert!(!logs.contains(&secret_salt));
    assert!(!logs.contains(&secret_seller_token));

    let _ = shutdown_tx.send(true);
    srv_handle.abort();
    watcher_handle.await.unwrap();
}

#[tokio::test]
async fn demo_timeout_raii_guard_recovers_on_bounded_deadline_and_background_panic() {
    // Part A: Bounded overall simulation deadline triggers deterministic compensating cancel_invoice,
    //         clears withhold_settle + inflight, and restores 100% of Buyer UDT in MockFiberTrio.
    {
        let tmp = TempDirGuard::new("story42_deadline_guard");
        let udt = default_udt_script();
        let trio = MockFiberTrio::spawn(udt.clone()).await;
        let cfg = build_test_config(
            tmp.path(),
            &trio.buyer_url,
            &trio.lsp_url,
            &trio.seller_url,
            &udt,
            &[
                ("DEFAULT_INVOICE_EXPIRY_SECS", "120"),
                ("SETTLE_SAFETY_MARGIN_SECS", "30"),
            ],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        store.ensure_root_dir().await.unwrap();
        let vault = Arc::new(RamPreimageVault::new());
        let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
        let rebalance_lock = Arc::new(RwLock::new(()));
        let drop_service = Arc::new(
            DropService::new(
                Arc::clone(&cfg),
                store,
                repo.clone(),
                Arc::clone(&gw),
                vault.clone(),
            )
            .with_rebalance_lock(Arc::clone(&rebalance_lock))
            .with_demo_timeout_hold_duration(Duration::from_secs(5))
            .with_demo_timeout_overall_deadline(Duration::from_millis(120)),
        );

        let permit = drop_service.try_acquire_attestation_permit().unwrap();
        let created = drop_service
            .create_drop_with_permit(
                permit,
                CreateDropInput {
                    filename: "deadline-guard.png".to_string(),
                    plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                    net_udt_base: 40_000_000,
                    is_demo: true,
                },
            )
            .await
            .unwrap();

        let outcome = drop_service
            .demo_timeout(created.drop_id.as_str())
            .await
            .unwrap();
        assert_eq!(outcome.status, "SimulatingTimeout");

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let rec = repo.get_drop(&created.drop_id).await.unwrap().unwrap();
            let withhold = vault.is_withhold_settle(&created.drop_id).await;
            if rec.status == DropStatus::Cancelled && !withhold && rebalance_lock.try_write().is_ok()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "bounded deadline compensating cleanup did not finish in time"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert!(vault.get(&created.drop_id).await.is_none());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            1
        );

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let post_buyer = direct_list_channels(&http, &trio.buyer_url).await;
        assert_eq!(
            channel_local_balance(&post_buyer[0]),
            INITIAL_DIRECTIONAL_UDT_BASE
        );
        assert!(post_buyer[0]["pending_tlcs"].as_array().unwrap().is_empty());
    }

    // Part B: Background task panic inside `seller_cancel_invoice` unwinds `TimeoutSimulationGuard`,
    //         spawns Drop compensation, executes retry `seller_cancel_invoice`, clears
    //         `withhold_settle` + `demo_pay_inflight`, and transitions Held -> Cancelled + AutoRefund.
    {
        let tmp = TempDirGuard::new("story42_panic_guard");
        let udt = default_udt_script();
        let cfg = build_test_config(
            tmp.path(),
            "http://127.0.0.1:18227",
            "http://127.0.0.1:18228",
            "http://127.0.0.1:18229",
            &udt,
            &[
                ("DEFAULT_INVOICE_EXPIRY_SECS", "120"),
                ("SETTLE_SAFETY_MARGIN_SECS", "30"),
            ],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        store.ensure_root_dir().await.unwrap();
        let vault = Arc::new(RamPreimageVault::new());
        let gw = Arc::new(ScriptedTimeoutGateway::default());
        gw.panic_on_first_cancel.store(true, Ordering::SeqCst);

        let now = current_unix_secs();
        let (rec, k, _) = make_drop_record(DropStatus::Pending, true, 20_000_000, now, now + 3_600);
        repo.insert_drop(&rec).await.unwrap();
        vault.insert(&rec.drop_id, k).await;
        gw.set_invoice_sequence(
            &rec.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );

        let rebalance_lock = Arc::new(RwLock::new(()));
        let drop_service = Arc::new(
            DropService::new(
                Arc::clone(&cfg),
                store,
                repo.clone(),
                gw.clone(),
                vault.clone(),
            )
            .with_rebalance_lock(Arc::clone(&rebalance_lock))
            .with_demo_timeout_hold_duration(Duration::from_millis(50)),
        );

        let outcome = drop_service
            .demo_timeout(rec.drop_id.as_str())
            .await
            .unwrap();
        assert_eq!(outcome.status, "SimulatingTimeout");

        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let fresh = repo.get_drop(&rec.drop_id).await.unwrap().unwrap();
            let withhold = vault.is_withhold_settle(&rec.drop_id).await;
            if fresh.status == DropStatus::Cancelled
                && !withhold
                && rebalance_lock.try_write().is_ok()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "RAII panic guard did not complete cleanup (status={:?}, withhold={})",
                fresh.status,
                withhold
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        assert_eq!(gw.cancel_calls.lock().unwrap().len(), 2);
        assert!(gw.settle_calls.lock().unwrap().is_empty());
        assert!(vault.get(&rec.drop_id).await.is_none());
        assert_eq!(
            repo.get_telemetry_counters()
                .await
                .unwrap()
                .auto_refunds_count,
            1
        );
    }
}

#[tokio::test]
async fn demo_timeout_cross_endpoint_single_flight_abort_dispatch_failure_and_watcher_handoff() {
    // Part A: Deterministic cross-endpoint single-flight ALREADY_INFLIGHT (no watcher race),
    //         is_demo==true lifecycle_lock 409, Pending past expiry_unix 409, and HTTP future abort.
    {
        let tmp = TempDirGuard::new("story42_single_flight");
        let udt = default_udt_script();
        let cfg = build_test_config(
            tmp.path(),
            "http://127.0.0.1:18227",
            "http://127.0.0.1:18228",
            "http://127.0.0.1:18229",
            &udt,
            &[
                ("SETTLE_SAFETY_MARGIN_SECS", "30"),
                ("DEFAULT_INVOICE_EXPIRY_SECS", "120"),
            ],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        store.ensure_root_dir().await.unwrap();
        let vault = Arc::new(RamPreimageVault::new());
        let gw = Arc::new(ScriptedTimeoutGateway::default());
        let rebalance_lock = Arc::new(RwLock::new(()));
        let drop_service = Arc::new(
            DropService::new(
                Arc::clone(&cfg),
                store.clone(),
                repo.clone(),
                gw.clone(),
                vault.clone(),
            )
            .with_rebalance_lock(Arc::clone(&rebalance_lock))
            .with_demo_timeout_hold_duration(Duration::from_millis(80)),
        );
        let coordinator = Arc::clone(drop_service.state_coordinator());
        let app = build_router_with_drop_service(
            Arc::clone(&cfg),
            store,
            repo.clone(),
            Arc::clone(&drop_service),
        );

        let now = current_unix_secs();

        // 1. is_demo == true with held lifecycle_lock -> 409 ALREADY_INFLIGHT
        let (rec_locked, k_locked, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_locked).await.unwrap();
        vault.insert(&rec_locked.drop_id, k_locked).await;
        let held_lock = coordinator.acquire_lifecycle_lock(&rec_locked.drop_id).await;
        let (st_lck, _, j_lck) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_locked.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_lck, StatusCode::CONFLICT);
        assert_eq!(j_lck["error"]["code"], "ALREADY_INFLIGHT");
        drop(held_lock);

        // 2. Pending with now_unix >= expiry_unix -> 409 STATE_CONFLICT
        let (rec_past, _, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now - 100, now - 1);
        repo.insert_drop(&rec_past).await.unwrap();
        let (st_past, _, j_past) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_past.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_past, StatusCode::CONFLICT);
        assert_eq!(j_past["error"]["code"], "STATE_CONFLICT");

        // 3. demo-timeout in flight (Pending, no watcher running) blocks BOTH demo-pay and demo-timeout
        //    with exact error.code == "ALREADY_INFLIGHT".
        let (rec_a, k_a, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_a).await.unwrap();
        vault.insert(&rec_a.drop_id, k_a).await;
        gw.set_invoice_sequence(
            &rec_a.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );

        let (st_202, _, _) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_a.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_202, StatusCode::ACCEPTED);
        assert_eq!(
            repo.get_drop(&rec_a.drop_id).await.unwrap().unwrap().status,
            DropStatus::Pending
        );

        for ep in ["demo-pay", "demo-timeout"] {
            let (st_c, _, j_c) = read_http_json(
                app.clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(format!("/api/drops/{}/{ep}", rec_a.drop_id))
                            .body(Body::from("{}"))
                            .unwrap(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(st_c, StatusCode::CONFLICT);
            assert_eq!(j_c["error"]["code"], "ALREADY_INFLIGHT");
        }

        let wait_a = Instant::now() + Duration::from_secs(4);
        while repo.get_drop(&rec_a.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
        {
            assert!(Instant::now() < wait_a);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        while rebalance_lock.try_write().is_err() {
            assert!(Instant::now() < wait_a);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 4. demo-pay -> demo-timeout while Pending:
        //    - while buyer_get_payment is Inflight -> 409 ALREADY_INFLIGHT and !withhold_settle
        //    - once buyer_get_payment flips Failed -> demo-timeout recovers and succeeds (202)
        let (rec_b, k_b, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_b).await.unwrap();
        vault.insert(&rec_b.drop_id, k_b).await;
        gw.set_invoice_sequence(
            &rec_b.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_b.payment_hash.clone(),
            Ok(PaymentResult {
                status: FiberPaymentStatus::Inflight,
                fee_base: Some(150_000),
                payment_preimage_hex: None,
            }),
        );
        let (st_dp, _, _) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-pay", rec_b.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_dp, StatusCode::ACCEPTED);

        let (st_dt_block, _, j_dt_block) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_b.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_dt_block, StatusCode::CONFLICT);
        assert_eq!(j_dt_block["error"]["code"], "ALREADY_INFLIGHT");
        assert!(!vault.is_withhold_settle(&rec_b.drop_id).await);

        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_b.payment_hash.clone(),
            Ok(PaymentResult {
                status: FiberPaymentStatus::Failed,
                fee_base: None,
                payment_preimage_hex: None,
            }),
        );
        let (st_dt_ok, _, _) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_b.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_dt_ok, StatusCode::ACCEPTED);

        let wait_b = Instant::now() + Duration::from_secs(4);
        while repo.get_drop(&rec_b.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
        {
            assert!(Instant::now() < wait_b);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        while rebalance_lock.try_write().is_err() {
            assert!(Instant::now() < wait_b);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 5. Aborting live demo_timeout_at future mid-buyer_send_payment completes cleanly
        //    without stranding inflight, withhold_settle, or locked TLC.
        let (rec_ab, k_ab, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_ab).await.unwrap();
        vault.insert(&rec_ab.drop_id, k_ab).await;
        gw.set_invoice_sequence(
            &rec_ab.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        let entered_sp = Arc::new(Notify::new());
        let proceed_sp = Arc::new(Notify::new());
        gw.set_send_payment_gate(Arc::clone(&entered_sp), Arc::clone(&proceed_sp));

        let ds_clone = Arc::clone(&drop_service);
        let ab_id = rec_ab.drop_id.clone();
        let ab_handle = tokio::spawn(async move { ds_clone.demo_timeout(ab_id.as_str()).await });
        entered_sp.notified().await;
        ab_handle.abort();
        let _ = ab_handle.await;
        gw.clear_send_payment_gate();
        proceed_sp.notify_one();

        let wait_ab = Instant::now() + Duration::from_secs(4);
        while repo
            .get_drop(&rec_ab.drop_id)
            .await
            .unwrap()
            .unwrap()
            .status
            != DropStatus::Cancelled
            || vault.is_withhold_settle(&rec_ab.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_ab);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // Part B: Immediate PaymentResult::Failed cleanup, ambiguous send_payment Err + Inflight
    //         compensation, buyer_send_payment panic after TLC lock, cancel retry,
    //         TransientExhausted K purge -> SettlementWatcher handoff, and Paid / Expired handling.
    {
        let tmp = TempDirGuard::new("story42_branches");
        let udt = default_udt_script();
        let cfg = build_test_config(
            tmp.path(),
            "http://127.0.0.1:18227",
            "http://127.0.0.1:18228",
            "http://127.0.0.1:18229",
            &udt,
            &[
                ("SETTLE_SAFETY_MARGIN_SECS", "30"),
                ("ENABLE_HOLD_INVOICE_REISSUE", "true"),
            ],
        );
        let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
        let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        store.ensure_root_dir().await.unwrap();
        let vault = Arc::new(RamPreimageVault::new());
        let gw = Arc::new(ScriptedTimeoutGateway::default());
        let rebalance_lock = Arc::new(RwLock::new(()));
        let drop_service = Arc::new(
            DropService::new(
                Arc::clone(&cfg),
                store.clone(),
                repo.clone(),
                gw.clone(),
                vault.clone(),
            )
            .with_rebalance_lock(Arc::clone(&rebalance_lock))
            .with_demo_timeout_hold_duration(Duration::from_millis(40)),
        );
        let app = build_router_with_drop_service(
            Arc::clone(&cfg),
            store,
            repo.clone(),
            Arc::clone(&drop_service),
        );
        let watcher = SettlementWatcher::new(
            Arc::clone(&cfg),
            repo.clone(),
            gw.clone(),
            vault.clone(),
            Arc::clone(drop_service.state_coordinator()),
        );

        let now = current_unix_secs();

        // 1. Immediate PaymentResult::Failed -> 502, !withhold_settle, Pending, no cancel_invoice,
        //    and retryable immediately afterwards.
        let (rec_imm, k_imm, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_imm).await.unwrap();
        vault.insert(&rec_imm.drop_id, k_imm).await;
        gw.push_send_payment_result(Ok(PaymentResult {
            status: FiberPaymentStatus::Failed,
            fee_base: None,
            payment_preimage_hex: None,
        }));
        let err_imm = drop_service
            .demo_timeout(rec_imm.drop_id.as_str())
            .await
            .unwrap_err();
        assert!(matches!(err_imm, DomainError::UpstreamRpc(_)));
        assert!(!vault.is_withhold_settle(&rec_imm.drop_id).await);
        assert!(vault.get(&rec_imm.drop_id).await.is_some());
        assert_eq!(
            repo.get_drop(&rec_imm.drop_id).await.unwrap().unwrap().status,
            DropStatus::Pending
        );
        assert!(gw.cancel_calls.lock().unwrap().is_empty());

        // 2. Ambiguous send_payment Err when buyer_get_payment reports Inflight -> returns 502,
        //    background compensation cancels TLC, clears withhold_settle, increments auto_refund.
        let (rec_amb, k_amb, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_amb).await.unwrap();
        vault.insert(&rec_amb.drop_id, k_amb).await;
        gw.set_invoice_sequence(
            &rec_amb.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_amb.payment_hash.clone(),
            Ok(PaymentResult {
                status: FiberPaymentStatus::Inflight,
                fee_base: Some(150_000),
                payment_preimage_hex: None,
            }),
        );
        gw.push_send_payment_result(Err(DomainError::UpstreamRpc(
            "[fnn-buyer] RPC 'send_payment' transport error: timed out".to_string(),
        )));
        let err_amb = drop_service
            .demo_timeout(rec_amb.drop_id.as_str())
            .await
            .unwrap_err();
        assert!(matches!(err_amb, DomainError::UpstreamRpc(_)));
        let wait_amb = Instant::now() + Duration::from_secs(3);
        while repo
            .get_drop(&rec_amb.drop_id)
            .await
            .unwrap()
            .unwrap()
            .status
            != DropStatus::Cancelled
            || vault.is_withhold_settle(&rec_amb.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_amb);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(vault.get(&rec_amb.drop_id).await.is_none());

        // 3. Panic inside buyer_send_payment after locking Received TLC -> RAII guard checks
        //    seller_get_invoice, cancels TLC instead of clearing withhold_settle and settling!
        let (rec_sp, k_sp, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_sp).await.unwrap();
        vault.insert(&rec_sp.drop_id, k_sp).await;
        *gw.panic_on_send_payment_after_lock.lock().unwrap() = Some(rec_sp.payment_hash.clone());
        let err_sp = drop_service
            .demo_timeout(rec_sp.drop_id.as_str())
            .await
            .unwrap_err();
        assert!(matches!(err_sp, DomainError::Internal(_)));
        let wait_sp = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_sp.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
            || vault.is_withhold_settle(&rec_sp.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_sp);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gw.settle_calls.lock().unwrap().is_empty());

        // 4. cancel_invoice transient retry succeeds on attempt 2.
        let (rec_rt, k_rt, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_rt).await.unwrap();
        vault.insert(&rec_rt.drop_id, k_rt).await;
        gw.set_invoice_sequence(
            &rec_rt.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        gw.push_cancel_result(Err(DomainError::UpstreamRpc(
            "[fnn-seller] RPC 'cancel_invoice' HTTP 500: temporary".to_string(),
        )));
        gw.push_cancel_result(Ok(()));
        drop_service
            .demo_timeout(rec_rt.drop_id.as_str())
            .await
            .unwrap();
        let wait_rt = Instant::now() + Duration::from_secs(4);
        while repo.get_drop(&rec_rt.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_rt);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 5. cancel_invoice TransientExhausted (3 failures) purges K + clears withhold_settle;
        //    next SettlementWatcher::tick_once must cancel (NEVER settle!) once Fiber recovers.
        let (rec_exh, k_exh, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_exh).await.unwrap();
        vault.insert(&rec_exh.drop_id, k_exh).await;
        gw.set_invoice_sequence(
            &rec_exh.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        for _ in 0..3 {
            gw.push_cancel_result(Err(DomainError::UpstreamRpc(
                "[fnn-seller] RPC 'cancel_invoice' transport error: down".to_string(),
            )));
        }
        drop_service
            .demo_timeout(rec_exh.drop_id.as_str())
            .await
            .unwrap();
        let wait_exh = Instant::now() + Duration::from_secs(4);
        while vault.get(&rec_exh.drop_id).await.is_some()
            || vault.is_withhold_settle(&rec_exh.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_exh);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            repo.get_drop(&rec_exh.drop_id).await.unwrap().unwrap().status,
            DropStatus::Held
        );
        watcher.tick_once(now + 2).await.unwrap();
        assert_eq!(
            repo.get_drop(&rec_exh.drop_id).await.unwrap().unwrap().status,
            DropStatus::Cancelled
        );
        assert!(gw.settle_calls.lock().unwrap().is_empty());

        // 6. Expired invoice observed in demo-timeout commits Expired and purges K even with
        //    ENABLE_HOLD_INVOICE_REISSUE=true; already-Paid invoice reconciles Settled.
        let (rec_exp, k_exp, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_exp).await.unwrap();
        vault.insert(&rec_exp.drop_id, k_exp).await;
        gw.set_invoice_sequence(
            &rec_exp.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Expired,
                tlc_expiry_unix: None,
            })],
        );
        drop_service
            .demo_timeout(rec_exp.drop_id.as_str())
            .await
            .unwrap();
        let wait_exp = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_exp.drop_id).await.unwrap().unwrap().status != DropStatus::Expired
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_exp);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(vault.get(&rec_exp.drop_id).await.is_none());

        let (rec_paid, k_paid, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_paid).await.unwrap();
        vault.insert(&rec_paid.drop_id, k_paid).await;
        gw.set_invoice_sequence(
            &rec_paid.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Paid,
                tlc_expiry_unix: None,
            })],
        );
        drop_service
            .demo_timeout(rec_paid.drop_id.as_str())
            .await
            .unwrap();
        let wait_paid = Instant::now() + Duration::from_secs(3);
        while repo
            .get_drop(&rec_paid.drop_id)
            .await
            .unwrap()
            .unwrap()
            .status
            != DropStatus::Settled
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_paid);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 7. CancelRetryOutcome::NonTransientRpcError stops after 1 attempt (no 3x retry) and
        //    reconciles Expired / Cancelled / Paid / Received (purges K -> watcher) / Open (keeps K).
        let non_transient_err = || {
            Err(DomainError::UpstreamRpc(
                "[fnn-seller] RPC 'cancel_invoice' error: {\"code\":-32005,\"message\":\"cannot cancel\"}"
                    .to_string(),
            ))
        };

        // 7a. NonTransient -> seller_get_invoice reports Expired -> commits Expired without retry.
        let (rec_nt_exp, k_nt_exp, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_nt_exp).await.unwrap();
        vault.insert(&rec_nt_exp.drop_id, k_nt_exp).await;
        gw.set_invoice_sequence(
            &rec_nt_exp.payment_hash,
            vec![
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Received,
                    tlc_expiry_unix: Some(now + 3_600),
                }),
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Expired,
                    tlc_expiry_unix: None,
                }),
            ],
        );
        gw.push_cancel_result(non_transient_err());
        let calls_before_nt_exp = gw.cancel_calls.lock().unwrap().len();
        drop_service.demo_timeout(rec_nt_exp.drop_id.as_str()).await.unwrap();
        let wait_nt = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_nt_exp.drop_id).await.unwrap().unwrap().status != DropStatus::Expired
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_nt);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), calls_before_nt_exp + 1);
        assert!(vault.get(&rec_nt_exp.drop_id).await.is_none());

        // 7b. NonTransient -> seller_get_invoice reports Cancelled -> commits Cancelled + AutoRefund.
        let (rec_nt_can, k_nt_can, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_nt_can).await.unwrap();
        vault.insert(&rec_nt_can.drop_id, k_nt_can).await;
        let auto_before_nt_can = repo.get_telemetry_counters().await.unwrap().auto_refunds_count;
        gw.set_invoice_sequence(
            &rec_nt_can.payment_hash,
            vec![
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Received,
                    tlc_expiry_unix: Some(now + 3_600),
                }),
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Cancelled,
                    tlc_expiry_unix: None,
                }),
            ],
        );
        gw.push_cancel_result(non_transient_err());
        let calls_before_nt_can = gw.cancel_calls.lock().unwrap().len();
        drop_service.demo_timeout(rec_nt_can.drop_id.as_str()).await.unwrap();
        let wait_nt_can = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_nt_can.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_nt_can);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), calls_before_nt_can + 1);
        assert_eq!(
            repo.get_telemetry_counters().await.unwrap().auto_refunds_count,
            auto_before_nt_can + 1
        );

        // 7c. NonTransient -> seller_get_invoice reports Paid -> recovers K -> Settled.
        let (rec_nt_paid, k_nt_paid, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_nt_paid).await.unwrap();
        vault.insert(&rec_nt_paid.drop_id, k_nt_paid).await;
        gw.set_invoice_sequence(
            &rec_nt_paid.payment_hash,
            vec![
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Received,
                    tlc_expiry_unix: Some(now + 3_600),
                }),
                Ok(InvoiceState {
                    status: FiberInvoiceStatus::Paid,
                    tlc_expiry_unix: None,
                }),
            ],
        );
        gw.push_cancel_result(non_transient_err());
        drop_service.demo_timeout(rec_nt_paid.drop_id.as_str()).await.unwrap();
        let wait_nt_paid = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_nt_paid.drop_id).await.unwrap().unwrap().status != DropStatus::Settled
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_nt_paid);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 7d. NonTransient -> still Received -> purges K before clearing withhold_settle so next
        //     SettlementWatcher tick cancels rather than settles.
        let (rec_nt_recv, k_nt_recv, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_nt_recv).await.unwrap();
        vault.insert(&rec_nt_recv.drop_id, k_nt_recv).await;
        gw.set_invoice_sequence(
            &rec_nt_recv.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        gw.push_cancel_result(non_transient_err());
        let calls_before_nt_recv = gw.cancel_calls.lock().unwrap().len();
        drop_service.demo_timeout(rec_nt_recv.drop_id.as_str()).await.unwrap();
        let wait_nt_recv = Instant::now() + Duration::from_secs(3);
        while vault.get(&rec_nt_recv.drop_id).await.is_some()
            || vault.is_withhold_settle(&rec_nt_recv.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_nt_recv);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), calls_before_nt_recv + 1);
        assert_eq!(repo.get_drop(&rec_nt_recv.drop_id).await.unwrap().unwrap().status, DropStatus::Held);
        watcher.tick_once(now + 2).await.unwrap();
        assert_eq!(repo.get_drop(&rec_nt_recv.drop_id).await.unwrap().unwrap().status, DropStatus::Cancelled);

        // 8. Real-shaped UpstreamRpc from buyer_get_payment on buyer_send_payment Err:
        //    8a. "payment not found" -> Pending + K intact + 0 cancel calls.
        let (rec_nf, k_nf, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_nf).await.unwrap();
        vault.insert(&rec_nf.drop_id, k_nf).await;
        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_nf.payment_hash.clone(),
            Err(DomainError::UpstreamRpc(
                "[fnn-buyer] RPC 'get_payment' error: {\"code\":-32004,\"message\":\"payment not found\"}"
                    .to_string(),
            )),
        );
        gw.push_send_payment_result(Err(DomainError::UpstreamRpc(
            "[fnn-buyer] RPC 'send_payment' transport error: timed out".to_string(),
        )));
        let cancel_before_nf = gw.cancel_calls.lock().unwrap().len();
        let err_nf = drop_service.demo_timeout(rec_nf.drop_id.as_str()).await.unwrap_err();
        assert!(matches!(err_nf, DomainError::UpstreamRpc(_)));
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_nf);
        assert_eq!(repo.get_drop(&rec_nf.drop_id).await.unwrap().unwrap().status, DropStatus::Pending);
        assert!(vault.get(&rec_nf.drop_id).await.is_some());
        assert!(!vault.is_withhold_settle(&rec_nf.drop_id).await);

        //    8b. Transport error on buyer_get_payment -> compensating cancel cleans up TLC + locks.
        let (rec_tr, k_tr, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_tr).await.unwrap();
        vault.insert(&rec_tr.drop_id, k_tr).await;
        gw.set_invoice_sequence(
            &rec_tr.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Received,
                tlc_expiry_unix: Some(now + 3_600),
            })],
        );
        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_tr.payment_hash.clone(),
            Err(DomainError::UpstreamRpc(
                "[fnn-buyer] RPC 'get_payment' transport error: connection reset".to_string(),
            )),
        );
        gw.push_send_payment_result(Err(DomainError::UpstreamRpc(
            "[fnn-buyer] RPC 'send_payment' transport error: timed out".to_string(),
        )));
        let err_tr = drop_service.demo_timeout(rec_tr.drop_id.as_str()).await.unwrap_err();
        assert!(matches!(err_tr, DomainError::UpstreamRpc(_)));
        let wait_tr = Instant::now() + Duration::from_secs(3);
        while repo.get_drop(&rec_tr.drop_id).await.unwrap().unwrap().status != DropStatus::Cancelled
            || vault.is_withhold_settle(&rec_tr.drop_id).await
            || rebalance_lock.try_write().is_err()
        {
            assert!(Instant::now() < wait_tr);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 9. Pre-dispatch panic while invoice remains Open and buyer_get_payment returns "not found"
        //    (`confirmed_no_payment == true`): preserves Pending + K, 0 cancel calls!
        let (rec_p0, k_p0, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_p0).await.unwrap();
        vault.insert(&rec_p0.drop_id, k_p0).await;
        gw.panic_on_send_payment_before_lock.store(true, Ordering::SeqCst);
        let cancel_before_p0 = gw.cancel_calls.lock().unwrap().len();
        let err_p0 = drop_service.demo_timeout(rec_p0.drop_id.as_str()).await.unwrap_err();
        assert!(matches!(err_p0, DomainError::Internal(_)));
        let wait_p0 = Instant::now() + Duration::from_secs(3);
        while vault.is_withhold_settle(&rec_p0.drop_id).await || rebalance_lock.try_write().is_err() {
            assert!(Instant::now() < wait_p0);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_p0);
        assert_eq!(repo.get_drop(&rec_p0.drop_id).await.unwrap().unwrap().status, DropStatus::Pending);
        assert!(vault.get(&rec_p0.drop_id).await.is_some());

        // 10. Cross-story interaction: concurrent Story 4.1 POST /cancel is rejected with 409
        //     ALREADY_INFLIGHT while demo-timeout runs, AND external terminal commit during
        //     run_simulation_inner exits cleanly without duplicate cancel_invoice.
        let (rec_xs, k_xs, tok_xs) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_xs).await.unwrap();
        vault.insert(&rec_xs.drop_id, k_xs).await;
        gw.set_invoice_sequence(
            &rec_xs.payment_hash,
            vec![Ok(InvoiceState {
                status: FiberInvoiceStatus::Open,
                tlc_expiry_unix: None,
            })],
        );
        let (st_xs_dt, _, _) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-timeout", rec_xs.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_xs_dt, StatusCode::ACCEPTED);

        let (st_xs_cancel, _, j_xs_cancel) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/cancel", rec_xs.drop_id))
                        .header("X-Seller-Token", &tok_xs)
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_xs_cancel, StatusCode::CONFLICT);
        assert_eq!(j_xs_cancel["error"]["code"], "ALREADY_INFLIGHT");

        // Commit terminal Cancelled externally while run_simulation_inner polls Pending.
        let cancel_before_ext = gw.cancel_calls.lock().unwrap().len();
        let auto_before_ext = repo.get_telemetry_counters().await.unwrap().auto_refunds_count;
        drop_service
            .state_coordinator()
            .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
                drop_id: rec_xs.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Cancelled,
                settled_preimage_hex: None,
                counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
                updated_at: now + 1,
            })
            .await
            .unwrap();
        let wait_xs = Instant::now() + Duration::from_secs(3);
        while vault.is_withhold_settle(&rec_xs.drop_id).await || rebalance_lock.try_write().is_err() {
            assert!(Instant::now() < wait_xs);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_ext);
        assert_eq!(
            repo.get_telemetry_counters().await.unwrap().auto_refunds_count,
            auto_before_ext
        );

        // 11. demo_pay.rs clears stale DemoPay inflight entry when buyer_get_payment returns
        //     UpstreamRpc "payment not found" after an ambiguous failure.
        let (rec_dp_nf, k_dp_nf, _) =
            make_drop_record(DropStatus::Pending, true, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec_dp_nf).await.unwrap();
        vault.insert(&rec_dp_nf.drop_id, k_dp_nf).await;
        gw.buyer_get_payment_results.lock().unwrap().insert(
            rec_dp_nf.payment_hash.clone(),
            Ok(PaymentResult {
                status: FiberPaymentStatus::Inflight,
                fee_base: Some(150_000),
                payment_preimage_hex: None,
            }),
        );
        gw.push_send_payment_result(Err(DomainError::UpstreamRpc(
            "[fnn-buyer] RPC 'send_payment' transport error: timed out".to_string(),
        )));
        let _ = drop_service.demo_pay(rec_dp_nf.drop_id.as_str()).await.unwrap_err();
        gw.buyer_get_payment_results.lock().unwrap().remove(&rec_dp_nf.payment_hash);
        drop_service.demo_pay(rec_dp_nf.drop_id.as_str()).await.unwrap();
    }
}
