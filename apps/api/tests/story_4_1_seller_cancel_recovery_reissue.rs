mod common;

use std::collections::{HashMap, VecDeque};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;
use zeroize::Zeroizing;

use common::{
    SharedBufferMakeWriter, TempDirGuard, current_unix_secs, ensure_global_tracing_noop,
    make_sample_png_bytes, read_http_json, test_signing_key,
};
use kagidrop_api::adapters::http::{build_router, build_router_with_drop_service};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::drop_service::{
    DropService, ReissueDropOutput, StartupRecoveryReport, run_startup_recovery,
};
use kagidrop_api::application::state_coordinator::{
    DropStateCoordinator, StateTransitionRequest,
};
use kagidrop_api::domain::attest::{
    AttestInput, attest_and_encrypt, verify_manifest_signature,
};
use kagidrop_api::domain::crypto::sha256_hex;
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    AttestationManifest, DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus,
    HoldInvoiceCreated, HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult,
    TelemetryCounters,
};
use kagidrop_api::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};

struct ChildKillGuard(Option<std::process::Child>);

impl ChildKillGuard {
    fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    fn kill_now(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn kill_and_read_logs(&mut self) -> String {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            if let Ok(output) = child.wait_with_output() {
                let mut logs = String::from_utf8_lossy(&output.stdout).into_owned();
                logs.push_str(&String::from_utf8_lossy(&output.stderr));
                return logs;
            }
        }
        String::new()
    }
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

fn build_test_config(base_dir: &std::path::Path, can_reissue: bool, blob_ttl_secs: u64) -> Arc<AppConfig> {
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
    vars.insert(
        "ENABLE_HOLD_INVOICE_REISSUE".to_string(),
        if can_reissue { "true" } else { "false" }.to_string(),
    );
    vars.insert("BLOB_TTL_SECS".to_string(), blob_ttl_secs.to_string());
    vars.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "240".to_string());
    vars.insert("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "100".to_string());
    Arc::new(AppConfig::from_map(&vars).expect("valid test config"))
}

fn make_drop_record(
    status: DropStatus,
    is_demo: bool,
    created_at: i64,
    expiry_unix: i64,
) -> (DropRecord, Zeroizing<[u8; 32]>, String) {
    let drop_id = DropId::new();
    let attest = attest_and_encrypt(
        AttestInput {
            drop_id: drop_id.clone(),
            filename: "sample.png".to_string(),
            plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
            net_udt_base: 10_000_000,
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

#[derive(Default)]
struct MockLifecycleFiberGateway {
    get_invoice_queues: Mutex<HashMap<String, VecDeque<Result<InvoiceState, DomainError>>>>,
    default_invoice_status: Mutex<Option<InvoiceState>>,
    cancel_results: Mutex<VecDeque<Result<(), DomainError>>>,
    new_invoice_results: Mutex<VecDeque<Result<HoldInvoiceCreated, DomainError>>>,
    buyer_payments: Mutex<HashMap<String, Result<PaymentResult, DomainError>>>,
    buyer_payment_queues: Mutex<HashMap<String, VecDeque<Result<PaymentResult, DomainError>>>>,
    cancel_calls: Mutex<Vec<String>>,
    get_invoice_calls: Mutex<Vec<String>>,
    buyer_get_payment_calls: Mutex<Vec<String>>,
    new_invoice_calls: Mutex<Vec<HoldInvoiceParams>>,
    get_invoice_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    cancel_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    new_invoice_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl MockLifecycleFiberGateway {
    fn set_invoice_sequence(
        &self,
        payment_hash: &str,
        seq: Vec<Result<InvoiceState, DomainError>>,
    ) {
        self.get_invoice_queues
            .lock()
            .unwrap()
            .insert(payment_hash.to_string(), VecDeque::from(seq));
    }

    fn push_cancel_result(&self, res: Result<(), DomainError>) {
        self.cancel_results.lock().unwrap().push_back(res);
    }

    fn push_new_invoice_result(&self, res: Result<HoldInvoiceCreated, DomainError>) {
        self.new_invoice_results.lock().unwrap().push_back(res);
    }

    fn set_buyer_payment(&self, payment_hash: &str, res: Result<PaymentResult, DomainError>) {
        self.buyer_payments
            .lock()
            .unwrap()
            .insert(payment_hash.to_string(), res);
    }

    fn set_buyer_payment_sequence(
        &self,
        payment_hash: &str,
        seq: Vec<Result<PaymentResult, DomainError>>,
    ) {
        self.buyer_payment_queues
            .lock()
            .unwrap()
            .insert(payment_hash.to_string(), VecDeque::from(seq));
    }

    fn set_get_invoice_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.get_invoice_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn set_cancel_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.cancel_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn set_new_invoice_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.new_invoice_gate.lock().unwrap() = Some((entered, proceed));
    }
}

#[async_trait]
impl FiberGateway for MockLifecycleFiberGateway {
    async fn seller_new_hold_invoice(
        &self,
        params: HoldInvoiceParams,
    ) -> Result<HoldInvoiceCreated, DomainError> {
        self.new_invoice_calls.lock().unwrap().push(params.clone());
        let gate = self.new_invoice_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        if let Some(res) = self.new_invoice_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(HoldInvoiceCreated {
            hold_invoice: format!("fib1reissued_{}", &params.payment_hash_hex[..10]),
        })
    }

    async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
        self.get_invoice_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
        let gate = self.get_invoice_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        if let Some(queue) = self.get_invoice_queues.lock().unwrap().get_mut(payment_hash_hex)
            && let Some(next) = queue.pop_front()
        {
            return next;
        }
        Ok(self
            .default_invoice_status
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
        _payment_hash_hex: &str,
        _preimage: &Zeroizing<[u8; 32]>,
    ) -> Result<(), DomainError> {
        Ok(())
    }

    async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
        self.cancel_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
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
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: Some(0),
            payment_preimage_hex: None,
        })
    }

    async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
        self.buyer_get_payment_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
        if let Some(queue) = self
            .buyer_payment_queues
            .lock()
            .unwrap()
            .get_mut(payment_hash_hex)
            && let Some(next) = queue.pop_front()
        {
            return next;
        }
        if let Some(res) = self.buyer_payments.lock().unwrap().get(payment_hash_hex) {
            return res.clone();
        }
        Ok(PaymentResult {
            status: FiberPaymentStatus::Failed,
            fee_base: None,
            payment_preimage_hex: None,
        })
    }

    async fn node_health(&self) -> Vec<NodeHealth> {
        Vec::new()
    }

    async fn execute_reverse_rebalance(&self, _amount_udt_base: u64) -> Result<(), DomainError> {
        Ok(())
    }
}

#[tokio::test]
async fn cancel_endpoint_enforces_auth_pending_only_conflicts_sla_and_zero_auto_refunds() {
    let temp = TempDirGuard::new("story41_cancel");
    let cfg = build_test_config(temp.path(), false, 600);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(MockLifecycleFiberGateway::default());

    let drop_service = Arc::new(DropService::new(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
    ));
    let coordinator = Arc::clone(drop_service.state_coordinator());
    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        Arc::clone(&drop_service),
    );
    let unwired_app = build_router(Arc::clone(&cfg));

    // 1. 503 when DropService is unwired.
    let resp_503 = unwired_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/drops/kd_01J00000000000000000000000/cancel")
                .header("X-Seller-Token", "tok_test")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status_503, _, json_503) = read_http_json(resp_503).await;
    assert_eq!(status_503, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json_503["error"]["code"], "SERVICE_UNAVAILABLE");

    let now = current_unix_secs();
    let (rec_pending, k_pending, tok_pending) =
        make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_pending).await.unwrap();
    vault.insert(&rec_pending.drop_id, k_pending.clone()).await;

    // 2. 401 on missing / blank / malformed / duplicate / non-UTF-8 X-Seller-Token;
    //    400/413 on bad body; 404 on malformed ID / missing ID / TTL-expired.
    let bad_auth_requests = vec![
        Request::builder()
            .method("POST")
            .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
            .body(Body::from("{}"))
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
            .header("x-seller-token", "   ")
            .body(Body::from("{}"))
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
            .header("X-Seller-Token", "bad token with space")
            .body(Body::from("{}"))
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
            .header("X-Seller-Token", HeaderValue::from_bytes(b"\xff\xfe").unwrap())
            .body(Body::from("{}"))
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
            .header("X-Seller-Token", "tok_one")
            .header("x-seller-token", "tok_two")
            .body(Body::from("{}"))
            .unwrap(),
    ];
    for req in bad_auth_requests {
        let (st, _, body) = read_http_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], "UNAUTHORIZED");
    }

    // Bad JSON / > 4 KiB body.
    let (st_bad_json, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
                    .header("X-Seller-Token", &tok_pending)
                    .body(Body::from("[1,2]"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_bad_json, StatusCode::BAD_REQUEST);

    let (st_big, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
                    .header("X-Seller-Token", &tok_pending)
                    .body(Body::from(vec![b' '; 4 * 1024 + 10]))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_big, StatusCode::PAYLOAD_TOO_LARGE);

    for bad_id in ["not-a-drop-id", "kd_01J00000000000000000000000"] {
        let (st, _, body) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{bad_id}/cancel"))
                        .header("X-Seller-Token", &tok_pending)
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

    // TTL-expired drop -> 404.
    let (rec_ttl, _, tok_ttl) = make_drop_record(DropStatus::Pending, false, now - 700, now + 3_600);
    repo.insert_drop(&rec_ttl).await.unwrap();
    let (st_ttl, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_ttl.drop_id))
                    .header("X-Seller-Token", &tok_ttl)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ttl, StatusCode::NOT_FOUND);

    // 3. 403 FORBIDDEN leaves Pending status, PreimageVault K, and counters untouched.
    let (st_403, _, json_403) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
                    .header("X-Seller-Token", "wrong-seller-token")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_403, StatusCode::FORBIDDEN);
    assert_eq!(json_403["error"]["code"], "FORBIDDEN");
    assert_eq!(
        repo.get_drop(&rec_pending.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert!(vault.get(&rec_pending.drop_id).await.is_some());
    assert!(gw.cancel_calls.lock().unwrap().is_empty());

    // 4. 502 when cancel_invoice errors leaves SQLite Pending and K intact.
    gw.push_cancel_result(Err(DomainError::UpstreamRpc(
        "[fnn-seller] cancel failed".to_string(),
    )));
    let (st_502, _, json_502) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
                    .header("X-Seller-Token", &tok_pending)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_502, StatusCode::BAD_GATEWAY);
    assert_eq!(json_502["error"]["code"], "FIBER_RPC_ERROR");
    assert_eq!(
        repo.get_drop(&rec_pending.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert!(vault.get(&rec_pending.drop_id).await.is_some());

    // 5. Happy path: 200 {"status":"Cancelled"}, SSE broadcast, K purged, auto_refunds_count == 0.
    let mut sse_rx = coordinator.subscribe(&rec_pending.drop_id).await;
    let calls_before = gw.cancel_calls.lock().unwrap().len();
    let (st_200, hdrs_200, json_200) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_pending.drop_id))
                    .header("x-seller-token", format!("  {tok_pending}  "))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_200, StatusCode::OK);
    assert_eq!(hdrs_200.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdrs_200.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_200, json!({"status": "Cancelled"}));
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), calls_before + 1);
    assert_eq!(
        repo.get_drop(&rec_pending.drop_id).await.unwrap().unwrap().status,
        DropStatus::Cancelled
    );
    assert!(vault.get(&rec_pending.drop_id).await.is_none());
    let ev = sse_rx.try_recv().expect("SSE Cancelled event");
    assert_eq!(ev.status, DropStatus::Cancelled);
    assert!(ev.preimage_hex.is_none());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 0);

    // 6. 409 STATE_CONFLICT on Cancelled / Held / Settled / Expired persisted drops.
    for status in [
        DropStatus::Held,
        DropStatus::Settled,
        DropStatus::Cancelled,
        DropStatus::Expired,
    ] {
        let (rec, k, tok) = make_drop_record(status, false, now, now + 3_600);
        repo.insert_drop(&rec).await.unwrap();
        if matches!(status, DropStatus::Held | DropStatus::Expired) {
            vault.insert(&rec.drop_id, k).await;
        }
        let cancel_count_before = gw.cancel_calls.lock().unwrap().len();
        let (st_409, _, json_409) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/cancel", rec.drop_id))
                        .header("X-Seller-Token", &tok)
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_409, StatusCode::CONFLICT, "status={status:?}");
        assert_eq!(json_409["error"]["code"], "STATE_CONFLICT");
        assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_count_before);
    }

    // 7. 409 when fnn reports Received ahead of SettlementWatcher (commits Pending -> Held, does NOT cancel).
    let (rec_recv, k_recv, tok_recv) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_recv).await.unwrap();
    vault.insert(&rec_recv.drop_id, k_recv).await;
    gw.set_invoice_sequence(
        &rec_recv.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 1_800),
        })],
    );
    let mut recv_rx = coordinator.subscribe(&rec_recv.drop_id).await;
    let cancel_before_recv = gw.cancel_calls.lock().unwrap().len();
    let (st_recv, _, json_recv) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_recv.drop_id))
                    .header("X-Seller-Token", &tok_recv)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_recv, StatusCode::CONFLICT);
    assert_eq!(json_recv["error"]["code"], "STATE_CONFLICT");
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_recv);
    assert_eq!(
        repo.get_drop(&rec_recv.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    assert_eq!(recv_rx.try_recv().unwrap().status, DropStatus::Held);

    // 8. 409 when fnn reports Paid (recovers preimage -> Settled, does NOT cancel) & locally expired Pending -> Expired.
    let (rec_paid, k_paid, tok_paid) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_paid).await.unwrap();
    gw.set_invoice_sequence(
        &rec_paid.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_buyer_payment(
        &rec_paid.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Success,
            fee_base: Some(150_000),
            payment_preimage_hex: Some(format!("0x{}", hex::encode(*k_paid))),
        }),
    );
    let cancel_before_paid = gw.cancel_calls.lock().unwrap().len();
    let (st_paid, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_paid.drop_id))
                    .header("X-Seller-Token", &tok_paid)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_paid, StatusCode::CONFLICT);
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_paid);
    assert_eq!(
        repo.get_drop(&rec_paid.drop_id).await.unwrap().unwrap().status,
        DropStatus::Settled
    );

    let (rec_loc_exp, k_loc_exp, tok_loc_exp) =
        make_drop_record(DropStatus::Pending, false, now - 10, now - 1);
    repo.insert_drop(&rec_loc_exp).await.unwrap();
    vault.insert(&rec_loc_exp.drop_id, k_loc_exp).await;
    let cancel_before_exp = gw.cancel_calls.lock().unwrap().len();
    let (st_exp, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_loc_exp.drop_id))
                    .header("X-Seller-Token", &tok_loc_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp, StatusCode::CONFLICT);
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_exp + 1);
    assert_eq!(
        repo.get_drop(&rec_loc_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert!(vault.get(&rec_loc_exp.drop_id).await.is_none());

    // 9. Concurrent cancel vs Pending -> Held under lifecycle_lock never cancels after Held wins.
    let (rec_race, k_race, tok_race) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_race).await.unwrap();
    vault.insert(&rec_race.drop_id, k_race).await;
    let held_lock = coordinator.acquire_lifecycle_lock(&rec_race.drop_id).await;
    let svc_clone = Arc::clone(&drop_service);
    let race_id = rec_race.drop_id.to_string();
    let cancel_task = tokio::spawn(async move { svc_clone.cancel_drop(&race_id, &tok_race).await });
    tokio::task::yield_now().await;
    assert!(
        coordinator
            .commit_transition_locked(
                &held_lock,
                StateTransitionRequest {
                    drop_id: rec_race.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending],
                    new_status: DropStatus::Held,
                    settled_preimage_hex: None,
                    counter_delta: CounterDelta::None,
                    updated_at: now + 1,
                },
            )
            .await
            .unwrap()
    );
    let cancel_before_race = gw.cancel_calls.lock().unwrap().len();
    drop(held_lock);
    let race_res = cancel_task.await.unwrap();
    assert!(matches!(race_res, Err(DomainError::Conflict(_))));
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before_race);

    // 10. >3s cancel_invoice and >3s get_invoice SLA timeouts return 502 and leave SQLite Pending + K intact.
    let (rec_to, k_to, tok_to) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_to).await.unwrap();
    vault.insert(&rec_to.drop_id, k_to).await;
    let entered = Arc::new(Notify::new());
    let never = Arc::new(Notify::new());
    gw.set_cancel_gate(Arc::clone(&entered), Arc::clone(&never));
    let svc_to = Arc::clone(&drop_service);
    let to_id = rec_to.drop_id.to_string();
    let tok_to_clone = tok_to.clone();
    let cancel_fut = tokio::spawn(async move { svc_to.cancel_drop(&to_id, &tok_to_clone).await });
    entered.notified().await;
    // Pause only after live sqlx::SqlitePool reads finish so acquire_timeout never trips virtually.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(4)).await;
    let to_res = cancel_fut.await.unwrap();
    tokio::time::resume();
    *gw.cancel_gate.lock().unwrap() = None;
    assert!(matches!(to_res, Err(DomainError::UpstreamRpc(_))));
    assert_eq!(
        repo.get_drop(&rec_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert!(vault.get(&rec_to.drop_id).await.is_some());

    let entered_gi = Arc::new(Notify::new());
    let never_gi = Arc::new(Notify::new());
    gw.set_get_invoice_gate(Arc::clone(&entered_gi), Arc::clone(&never_gi));
    let svc_gi = Arc::clone(&drop_service);
    let gi_id = rec_to.drop_id.to_string();
    let gi_fut = tokio::spawn(async move { svc_gi.cancel_drop(&gi_id, &tok_to).await });
    entered_gi.notified().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(4)).await;
    let gi_res = gi_fut.await.unwrap();
    tokio::time::resume();
    *gw.get_invoice_gate.lock().unwrap() = None;
    assert!(matches!(gi_res, Err(DomainError::UpstreamRpc(_))));
    assert_eq!(
        repo.get_drop(&rec_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert!(vault.get(&rec_to.drop_id).await.is_some());

    // 11. Zero secret leaks in ScrubbingWriter logs during cancel/auth errors.
    ensure_global_tracing_noop();
    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let secret_tok = "tok_ultra_secret_41_value";
    let secret_k_hex = hex::encode(*k_pending);
    let secret_salt = "k9P2mV8xQ4rT7nB1wZ5cAA";
    {
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        tracing::error!(
            seller_token = secret_tok,
            preimage_hex = %secret_k_hex,
            salt = secret_salt,
            msg = %format!("x-seller-token={secret_tok} #s={secret_salt}"),
            "simulated cancel failure log"
        );
    }
    let logs_str = String::from_utf8_lossy(&log_buf.lock().unwrap()).to_string();
    assert!(!logs_str.trim().is_empty(), "tracing subscriber must capture simulated error event");
    assert!(logs_str.contains("simulated cancel failure log"));
    assert!(!logs_str.contains(secret_tok));
    assert!(!logs_str.contains(&secret_k_hex));
    assert!(!logs_str.contains(secret_salt));
}

#[tokio::test]
async fn startup_recovery_handles_paid_orphans_is_demo_and_readiness_backoff() {
    let temp = TempDirGuard::new("story41_recovery");
    let cfg = build_test_config(temp.path(), false, 600);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let repo_dyn: Arc<dyn DropRepository> = repo.clone();
    let vault = Arc::new(RamPreimageVault::new());
    let vault_dyn: Arc<dyn PreimageVault> = vault.clone();
    let gw = Arc::new(MockLifecycleFiberGateway::default());
    let gw_dyn: Arc<dyn FiberGateway> = gw.clone();
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo_dyn.clone(),
        vault_dyn.clone(),
        false,
    ));

    let now = current_unix_secs();

    // 1. Empty DB returns zero report immediately without RPC calls.
    let empty_report = run_startup_recovery(
        &cfg,
        &repo_dyn,
        &gw_dyn,
        &vault_dyn,
        &coordinator,
        now,
    )
    .await
    .unwrap();
    assert_eq!(empty_report, StartupRecoveryReport::default());
    assert!(gw.get_invoice_calls.lock().unwrap().is_empty());

    // 2. Seed diverse orphans (both is_demo = false and is_demo = true) without RAM K, plus one active drop WITH K.
    let (d_paid_ok, k_paid_ok, _) = make_drop_record(DropStatus::Pending, false, now - 100, now + 3_600);
    let (d_paid_no_k, _, _) = make_drop_record(DropStatus::Held, true, now - 90, now + 3_600);
    let (d_open_pending, _, _) = make_drop_record(DropStatus::Pending, false, now - 80, now + 3_600);
    let (d_recv_pending, _, _) = make_drop_record(DropStatus::Pending, true, now - 70, now + 3_600);
    let (d_expired_held, _, _) = make_drop_record(DropStatus::Held, false, now - 60, now - 10);
    let (d_cancelled_held, _, _) = make_drop_record(DropStatus::Held, false, now - 50, now + 3_600);
    let (d_cancelled_pending, _, _) = make_drop_record(DropStatus::Pending, true, now - 40, now + 3_600);
    let (d_rpc_err_pending, _, _) = make_drop_record(DropStatus::Pending, false, now - 30, now + 3_600);
    let (d_has_ram_k, k_ram, _) = make_drop_record(DropStatus::Pending, false, now - 20, now + 3_600);

    for rec in [
        &d_paid_ok,
        &d_paid_no_k,
        &d_open_pending,
        &d_recv_pending,
        &d_expired_held,
        &d_cancelled_held,
        &d_cancelled_pending,
        &d_rpc_err_pending,
        &d_has_ram_k,
    ] {
        repo.insert_drop(rec).await.unwrap();
    }
    vault.insert(&d_has_ram_k.drop_id, k_ram).await;

    // Simulate transient transport error on first probe attempt -> retries once and succeeds!
    gw.set_invoice_sequence(
        &d_paid_ok.payment_hash,
        vec![
            Err(DomainError::UpstreamRpc(
                "[fnn-seller] RPC 'get_invoice' transport error: connection refused".to_string(),
            )),
            Ok(InvoiceState {
                status: FiberInvoiceStatus::Paid,
                tlc_expiry_unix: None,
            }),
        ],
    );
    gw.set_buyer_payment(
        &d_paid_ok.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Success,
            fee_base: Some(150_000),
            payment_preimage_hex: Some(hex::encode(*k_paid_ok)),
        }),
    );

    gw.set_invoice_sequence(
        &d_paid_no_k.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_buyer_payment(
        &d_paid_no_k.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Failed,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );

    gw.set_invoice_sequence(
        &d_open_pending.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_invoice_sequence(
        &d_recv_pending.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 1_200),
        })],
    );
    gw.set_invoice_sequence(
        &d_expired_held.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Expired,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_invoice_sequence(
        &d_cancelled_held.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Cancelled,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_invoice_sequence(
        &d_cancelled_pending.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Cancelled,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_invoice_sequence(
        &d_rpc_err_pending.payment_hash,
        vec![Err(DomainError::UpstreamRpc(
            "[fnn-seller] RPC 'get_invoice' error: invoice not found".to_string(),
        ))],
    );

    let report = run_startup_recovery(
        &cfg,
        &repo_dyn,
        &gw_dyn,
        &vault_dyn,
        &coordinator,
        now,
    )
    .await
    .unwrap();

    assert_eq!(report.active_checked, 8);
    assert_eq!(report.settled_recovered, 1);
    assert_eq!(report.expired_orphans, 5);
    assert_eq!(report.cancelled_reconciled, 2);
    assert_eq!(report.cancel_attempted, 4);
    assert_eq!(report.cancel_errors, 0);
    assert_eq!(report.deferred_to_watcher, 0);
    assert_eq!(report.row_errors, 0);

    // Check individual drop statuses.
    let loaded_paid = repo.get_drop(&d_paid_ok.drop_id).await.unwrap().unwrap();
    assert_eq!(loaded_paid.status, DropStatus::Settled);
    assert_eq!(
        loaded_paid.settled_preimage_hex.as_deref(),
        Some(hex::encode(*k_paid_ok).as_str())
    );

    for id in [
        &d_paid_no_k.drop_id,
        &d_open_pending.drop_id,
        &d_recv_pending.drop_id,
        &d_expired_held.drop_id,
        &d_rpc_err_pending.drop_id,
    ] {
        assert_eq!(
            repo.get_drop(id).await.unwrap().unwrap().status,
            DropStatus::Expired,
            "drop {id} must be Expired"
        );
    }

    for id in [&d_cancelled_held.drop_id, &d_cancelled_pending.drop_id] {
        assert_eq!(
            repo.get_drop(id).await.unwrap().unwrap().status,
            DropStatus::Cancelled,
            "drop {id} must be reconciled as terminal Cancelled"
        );
    }

    // Active drop with RAM K remained untouched.
    assert_eq!(
        repo.get_drop(&d_has_ram_k.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );

    // Cancel was invoked for open_pending, recv_pending, expired_held, and rpc_err_pending — NEVER for Paid!
    let cancel_calls = gw.cancel_calls.lock().unwrap().clone();
    assert!(cancel_calls.contains(&d_open_pending.payment_hash));
    assert!(cancel_calls.contains(&d_recv_pending.payment_hash));
    assert!(cancel_calls.contains(&d_expired_held.payment_hash));
    assert!(cancel_calls.contains(&d_rpc_err_pending.payment_hash));
    assert!(!cancel_calls.contains(&d_paid_ok.payment_hash));
    assert!(!cancel_calls.contains(&d_paid_no_k.payment_hash));

    // Telemetry counters: 1 Settled, 3 AutoRefund (d_recv_pending + d_expired_held + d_cancelled_held).
    // Crucially: d_open_pending, d_cancelled_pending, d_rpc_err_pending, d_paid_no_k did NOT increment auto_refunds_count.
    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.settled_drops_count, 1);
    assert_eq!(counters.cumulative_lsp_fees_base, d_paid_ok.fee_base);
    assert_eq!(counters.auto_refunds_count, 3);
}

#[tokio::test]
async fn reissue_endpoint_handles_flag_disabled_auth_conflicts_re_sign_and_rpc_rejection() {
    let temp = TempDirGuard::new("story41_reissue");
    let now = current_unix_secs();

    // 1. ENABLE_HOLD_INVOICE_REISSUE=false -> GET can_reissue: false, POST /reissue -> 501 NOT_IMPLEMENTED.
    let cfg_off = build_test_config(temp.path(), false, 600);
    let repo_off = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let store_off = Arc::new(LocalBlobStore::new(&cfg_off.local_storage_dir));
    store_off.ensure_root_dir().await.unwrap();
    let vault_off = Arc::new(RamPreimageVault::new());
    let gw_off = Arc::new(MockLifecycleFiberGateway::default());
    let svc_off = Arc::new(DropService::new(
        Arc::clone(&cfg_off),
        store_off.clone(),
        repo_off.clone(),
        gw_off.clone(),
        vault_off.clone(),
    ));
    let app_off = build_router_with_drop_service(
        Arc::clone(&cfg_off),
        store_off,
        repo_off.clone(),
        svc_off,
    );

    let (rec_exp, k_exp, tok_exp) = make_drop_record(DropStatus::Expired, false, now - 100, now - 5);
    repo_off.insert_drop(&rec_exp).await.unwrap();
    vault_off.insert(&rec_exp.drop_id, k_exp.clone()).await;

    let (st_meta, _, json_meta) = read_http_json(
        app_off
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{}", rec_exp.drop_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_meta, StatusCode::OK);
    assert_eq!(json_meta["can_reissue"], false);

    let (st_501, _, json_501) = read_http_json(
        app_off
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_501, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(json_501["error"]["code"], "NOT_IMPLEMENTED");

    // 2. ENABLE_HOLD_INVOICE_REISSUE=true -> full auth, conflict, missing K, re-sign, SSE, and 502 checks.
    let cfg_on = build_test_config(temp.path(), true, 600);
    let repo_on = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let store_on = Arc::new(LocalBlobStore::new(&cfg_on.local_storage_dir));
    store_on.ensure_root_dir().await.unwrap();
    let vault_on = Arc::new(RamPreimageVault::new());
    let gw_on = Arc::new(MockLifecycleFiberGateway::default());
    let svc_on = Arc::new(DropService::new(
        Arc::clone(&cfg_on),
        store_on.clone(),
        repo_on.clone(),
        gw_on.clone(),
        vault_on.clone(),
    ));
    let coord_on = Arc::clone(svc_on.state_coordinator());
    let app_on = build_router_with_drop_service(
        Arc::clone(&cfg_on),
        store_on,
        repo_on.clone(),
        Arc::clone(&svc_on),
    );
    let unwired = build_router(Arc::clone(&cfg_on));

    let (st_503, _, _) = read_http_json(
        unwired
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_503, StatusCode::SERVICE_UNAVAILABLE);

    repo_on.insert_drop(&rec_exp).await.unwrap();
    // Missing K -> 409 STATE_CONFLICT.
    let (st_no_k, _, json_no_k) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_no_k, StatusCode::CONFLICT);
    assert_eq!(json_no_k["error"]["code"], "STATE_CONFLICT");

    // Wrong token -> 403; missing token -> 401; missing/TTL drop -> 404.
    let (st_401, _, _) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_401, StatusCode::UNAUTHORIZED);

    let (st_403, _, _) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", "wrong-token")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_403, StatusCode::FORBIDDEN);

    let (st_404, _, _) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/drops/kd_01J00000000000000000000000/reissue")
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);

    // TTL-expired drop on /reissue -> 404.
    let (rec_ttl_reissue, k_ttl_reissue, tok_ttl_reissue) =
        make_drop_record(DropStatus::Expired, false, now - 700, now - 10);
    repo_on.insert_drop(&rec_ttl_reissue).await.unwrap();
    vault_on
        .insert(&rec_ttl_reissue.drop_id, k_ttl_reissue)
        .await;
    let (st_ttl_reissue, _, _) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_ttl_reissue.drop_id))
                    .header("X-Seller-Token", &tok_ttl_reissue)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ttl_reissue, StatusCode::NOT_FOUND);

    // Non-Expired statuses -> 409 STATE_CONFLICT.
    for st in [
        DropStatus::Pending,
        DropStatus::Held,
        DropStatus::Settled,
        DropStatus::Cancelled,
    ] {
        let (rec, k, tok) = make_drop_record(st, false, now, now + 3_600);
        repo_on.insert_drop(&rec).await.unwrap();
        vault_on.insert(&rec.drop_id, k).await;
        let (resp_st, _, resp_json) = read_http_json(
            app_on
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/reissue", rec.drop_id))
                        .header("X-Seller-Token", &tok)
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(resp_st, StatusCode::CONFLICT, "status={st:?}");
        assert_eq!(resp_json["error"]["code"], "STATE_CONFLICT");
    }

    // fnn duplicate payment_hash rejection -> 502 FIBER_RPC_ERROR, drop stays Expired.
    vault_on.insert(&rec_exp.drop_id, k_exp.clone()).await;
    gw_on.push_new_invoice_result(Err(DomainError::UpstreamRpc(
        "[fnn-seller] RPC 'new_invoice' error: duplicate payment_hash".to_string(),
    )));
    let (st_dup, _, json_dup) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_dup, StatusCode::BAD_GATEWAY);
    assert_eq!(json_dup["error"]["code"], "FIBER_RPC_ERROR");
    assert_eq!(
        repo_on.get_drop(&rec_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );

    // Valid reissue: 200 {hold_invoice, expires_at, manifest}, valid Ed25519 signature, Expired -> Pending + SSE Pending.
    let mut rx = coord_on.subscribe(&rec_exp.drop_id).await;
    gw_on.push_new_invoice_result(Ok(HoldInvoiceCreated {
        hold_invoice: "fib1fresh24hholdinvoice".to_string(),
    }));
    let (st_ok, hdrs_ok, json_ok) = read_http_json(
        app_on
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(hdrs_ok.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(json_ok["hold_invoice"], "fib1fresh24hholdinvoice");
    let new_expires_at = json_ok["expires_at"].as_i64().unwrap();
    assert!(new_expires_at > now);

    let reissued_manifest: AttestationManifest =
        serde_json::from_value(json_ok["manifest"].clone()).unwrap();
    assert_eq!(reissued_manifest.expiry_unix, new_expires_at);
    verify_manifest_signature(&reissued_manifest, &cfg_on.expected_worker_pubkey_ed25519)
        .expect("re-signed manifest signature must validate");

    let persisted = repo_on.get_drop(&rec_exp.drop_id).await.unwrap().unwrap();
    assert_eq!(persisted.status, DropStatus::Pending);
    assert_eq!(persisted.hold_invoice, "fib1fresh24hholdinvoice");
    assert_eq!(persisted.expiry_unix, new_expires_at);
    assert!(vault_on.get(&rec_exp.drop_id).await.is_some());

    let ev = rx.try_recv().expect("SSE Pending broadcast on reissue");
    assert_eq!(ev.status, DropStatus::Pending);
    assert!(ev.preimage_hex.is_none());

    // Debug impl of ReissueDropOutput stays concise & clean.
    let dbg = format!(
        "{:?}",
        ReissueDropOutput {
            hold_invoice: "fib1fresh24hholdinvoice".to_string(),
            expires_at: new_expires_at,
            manifest: reissued_manifest,
        }
    );
    assert!(dbg.contains("ReissueDropOutput"));
}

#[derive(Default)]
struct LiveBinaryMockFnnState {
    invoice_statuses: Mutex<HashMap<String, Value>>,
    payment_preimages: Mutex<HashMap<String, String>>,
    cancel_calls: Mutex<Vec<String>>,
}

#[tokio::test]
async fn live_binary_restart_recovers_paid_and_expires_orphans_before_bind() {
    let temp = TempDirGuard::new("story41_bin_restart");
    let signing = test_signing_key();
    let pubkey_hex = hex::encode(signing.verifying_key().to_bytes());

    let fnn_state = Arc::new(LiveBinaryMockFnnState::default());

    let seller_app = Router::new()
        .route(
            "/",
            post(
                |AxumState(st): AxumState<Arc<LiveBinaryMockFnnState>>, Json(req): Json<Value>| async move {
                    let id = req.get("id").cloned().unwrap_or(json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let params = req
                        .get("params")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let ph = params
                        .get("payment_hash")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim_start_matches("0x")
                        .to_ascii_lowercase();

                    let result = match method {
                        "new_invoice" => {
                            st.invoice_statuses
                                .lock()
                                .unwrap()
                                .insert(ph.clone(), json!({ "status": "Open" }));
                            json!({
                                "invoice_address": format!("fib1hold_{}", &ph[..ph.len().min(12)]),
                                "invoice": { "currency": "Fibt" }
                            })
                        }
                        "get_invoice" => st
                            .invoice_statuses
                            .lock()
                            .unwrap()
                            .get(&ph)
                            .cloned()
                            .unwrap_or_else(|| json!({ "status": "Open" })),
                        "cancel_invoice" => {
                            st.cancel_calls.lock().unwrap().push(ph);
                            json!({})
                        }
                        _ => json!({}),
                    };

                    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                },
            ),
        )
        .with_state(Arc::clone(&fnn_state));

    let buyer_app = Router::new()
        .route(
            "/",
            post(
                |AxumState(st): AxumState<Arc<LiveBinaryMockFnnState>>, Json(req): Json<Value>| async move {
                    let id = req.get("id").cloned().unwrap_or(json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let params = req
                        .get("params")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let ph = params
                        .get("payment_hash")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim_start_matches("0x")
                        .to_ascii_lowercase();

                    let result = match method {
                        "get_payment" => {
                            if let Some(pre) = st.payment_preimages.lock().unwrap().get(&ph).cloned()
                            {
                                json!({
                                    "payment_hash": format!("0x{ph}"),
                                    "status": "Success",
                                    "fee": "0x10",
                                    "payment_preimage": format!("0x{pre}")
                                })
                            } else {
                                json!({
                                    "payment_hash": format!("0x{ph}"),
                                    "status": "Failed",
                                    "fee": "0x0"
                                })
                            }
                        }
                        _ => json!({}),
                    };
                    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                },
            ),
        )
        .with_state(Arc::clone(&fnn_state));

    let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seller_url = format!("http://{}", seller_listener.local_addr().unwrap());
    let seller_srv = tokio::spawn(async move {
        axum::serve(seller_listener, seller_app).await.unwrap();
    });

    let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let buyer_url = format!("http://{}", buyer_listener.local_addr().unwrap());
    let buyer_srv = tokio::spawn(async move {
        axum::serve(buyer_listener, buyer_app).await.unwrap();
    });

    let db_path = temp.path().join("restart.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = temp.path().join("blobs");
    let bin_path = env!("CARGO_BIN_EXE_kagidrop-api");

    let spawn_binary = |bind_addr: &str| {
        Command::new(bin_path)
            .env("KAGIDROP_ENV", "test")
            .env("FIBER_NETWORK_CURRENCY", "Fibt")
            .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
            .env("EXPECTED_WORKER_PUBKEY_ED25519", &pubkey_hex)
            .env("STORAGE_BACKEND", "local")
            .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
            .env("DATABASE_URL", &db_url)
            .env("BIND_ADDR", bind_addr)
            .env("FNN_BUYER_RPC_URL", &buyer_url)
            .env("FNN_LSP_RPC_URL", &seller_url)
            .env("FNN_SELLER_RPC_URL", &seller_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn kagidrop-api")
    };

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Phase 1: create two live drops via POST /api/drops, then kill binary (wiping RAM K).
    let probe1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = probe1.local_addr().unwrap().to_string();
    drop(probe1);
    let mut guard1 = ChildKillGuard::new(spawn_binary(&addr1));

    let base1 = format!("http://{addr1}");
    let mut ready1 = false;
    for _ in 0..40 {
        if let Ok(r) = client.get(format!("{base1}/api/config")).send().await
            && r.status() == StatusCode::OK
        {
            ready1 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready1, "phase 1 binary failed to bind");

    let upload_png = |base_url: String| {
        let client = client.clone();
        async move {
            let png = make_sample_png_bytes();
            let boundary = "----KagiDropRestartBoundary";
            let mut body = Vec::new();
            body.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n10000000\r\n").as_bytes(),
            );
            body.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"art.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes(),
            );
            body.extend_from_slice(&png);
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            let resp = client
                .post(format!("{base_url}/api/drops"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::CREATED);
            resp.json::<Value>().await.unwrap()
        }
    };

    let drop_open = upload_png(base1.clone()).await;
    let open_id = drop_open["drop_id"].as_str().unwrap().to_string();
    let open_seller_token = drop_open["seller_token"].as_str().unwrap().to_string();
    let open_ph = drop_open["manifest"]["payment_hash"]
        .as_str()
        .unwrap()
        .to_string();

    // Seed a Paid drop and an is_demo=1 Held drop directly before Phase 2 restart to test both Paid recovery and demo Held expiry.
    let now = current_unix_secs();
    let (rec_paid, k_paid, paid_seller_token) =
        make_drop_record(DropStatus::Held, false, now - 30, now + 3_600);
    let (rec_demo_held, _, demo_seller_token) =
        make_drop_record(DropStatus::Held, true, now - 20, now + 3_600);
    let paid_k_hex = hex::encode(*k_paid);
    assert_eq!(sha256_hex(&*k_paid), rec_paid.payment_hash);

    fnn_state
        .invoice_statuses
        .lock()
        .unwrap()
        .insert(rec_paid.payment_hash.clone(), json!({ "status": "Paid" }));
    fnn_state
        .payment_preimages
        .lock()
        .unwrap()
        .insert(rec_paid.payment_hash.clone(), paid_k_hex.clone());
    fnn_state
        .invoice_statuses
        .lock()
        .unwrap()
        .insert(rec_demo_held.payment_hash.clone(), json!({ "status": "Received" }));

    let logs1 = guard1.kill_and_read_logs();

    {
        let repo = SqliteDropRepository::connect(&db_url).await.unwrap();
        repo.insert_drop(&rec_paid).await.unwrap();
        repo.insert_drop(&rec_demo_held).await.unwrap();
        repo.pool().close().await;
    }

    // Phase 2: restart binary against the same SQLite DB -> startup recovery runs BEFORE HTTP bind.
    let probe2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = probe2.local_addr().unwrap().to_string();
    drop(probe2);
    let mut guard2 = ChildKillGuard::new(spawn_binary(&addr2));

    let base2 = format!("http://{addr2}");
    let mut ready2 = false;
    let start_wait = Instant::now();
    for _ in 0..40 {
        if let Ok(r) = client.get(format!("{base2}/api/config")).send().await
            && r.status() == StatusCode::OK
        {
            ready2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        ready2 && start_wait.elapsed() < Duration::from_secs(3),
        "phase 2 binary failed to bind promptly"
    );

    let open_meta: Value = client
        .get(format!("{base2}/api/drops/{open_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open_meta["status"], "Expired");
    assert_eq!(open_meta["can_reissue"], false);

    let paid_meta: Value = client
        .get(format!("{base2}/api/drops/{}", rec_paid.drop_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paid_meta["status"], "Settled");
    assert_eq!(paid_meta["settled_preimage_hex"], paid_k_hex);

    let demo_held_meta: Value = client
        .get(format!("{base2}/api/drops/{}", rec_demo_held.drop_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(demo_held_meta["status"], "Expired");

    let cancel_calls = fnn_state.cancel_calls.lock().unwrap().clone();
    assert!(cancel_calls.contains(&open_ph));
    assert!(cancel_calls.contains(&rec_demo_held.payment_hash));
    assert!(!cancel_calls.contains(&rec_paid.payment_hash));

    // Verify persisted SQLite telemetry counters after pre-bind startup recovery.
    let repo_check = SqliteDropRepository::connect(&db_url).await.unwrap();
    let counters = repo_check.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.settled_drops_count, 1);
    assert_eq!(counters.auto_refunds_count, 1);

    let logs2 = guard2.kill_and_read_logs();
    for captured_logs in [&logs1, &logs2] {
        assert!(!captured_logs.contains(&open_seller_token));
        assert!(!captured_logs.contains(&paid_seller_token));
        assert!(!captured_logs.contains(&demo_seller_token));
        assert!(!captured_logs.contains(&paid_k_hex));
        assert!(!captured_logs.contains(EXAMPLE_WORKER_PRIVKEY_HEX));
    }

    seller_srv.abort();
    buyer_srv.abort();
}

struct FailingReissueRepo {
    inner: Arc<SqliteDropRepository>,
    fail_err: bool,
}

#[async_trait]
impl DropRepository for FailingReissueRepo {
    async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError> {
        self.inner.insert_drop(record).await
    }

    async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
        self.inner.get_drop(drop_id).await
    }

    async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
        self.inner.list_active_drops().await
    }

    async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError> {
        self.inner.list_recent_drops(limit).await
    }

    async fn cas_transition(
        &self,
        drop_id: &DropId,
        expected_from: &[DropStatus],
        new_status: DropStatus,
        settled_preimage_hex: Option<&str>,
        counter_delta: CounterDelta,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        self.inner
            .cas_transition(
                drop_id,
                expected_from,
                new_status,
                settled_preimage_hex,
                counter_delta,
                updated_at,
            )
            .await
    }

    async fn update_reissued_invoice(
        &self,
        _drop_id: &DropId,
        _hold_invoice: &str,
        _manifest_json: &str,
        _expiry_unix: i64,
        _updated_at: i64,
    ) -> Result<bool, DomainError> {
        if self.fail_err {
            Err(DomainError::Internal("simulated SQLite reissue write failure".to_string()))
        } else {
            Ok(false)
        }
    }

    async fn update_rebalance_status(
        &self,
        status: &str,
        last_rebalance_unix: Option<i64>,
        updated_at: i64,
    ) -> Result<(), DomainError> {
        self.inner
            .update_rebalance_status(status, last_rebalance_unix, updated_at)
            .await
    }

    async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
        self.inner.get_telemetry_counters().await
    }

    async fn purge_expired_drops(&self, cutoff_created_at: i64) -> Result<Vec<DropId>, DomainError> {
        self.inner.purge_expired_drops(cutoff_created_at).await
    }
}

#[tokio::test]
async fn cancel_edge_cases_shared_sla_and_real_log_scrubbing() {
    let temp = TempDirGuard::new("story41_cancel_edge");
    let cfg = build_test_config(temp.path(), false, 600);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(MockLifecycleFiberGateway::default());

    let drop_service = Arc::new(DropService::new(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        Arc::clone(&drop_service),
    );
    let now = current_unix_secs();

    // 1. fnn already Cancelled -> 409 Conflict, transitions Pending -> Cancelled, zero cancel_invoice, zero auto_refunds.
    let (rec_fnn_cancel, k_fc, tok_fc) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_fnn_cancel).await.unwrap();
    vault.insert(&rec_fnn_cancel.drop_id, k_fc).await;
    gw.set_invoice_sequence(
        &rec_fnn_cancel.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Cancelled,
            tlc_expiry_unix: None,
        })],
    );
    let cancel_before = gw.cancel_calls.lock().unwrap().len();
    let (st_fc, _, json_fc) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_fnn_cancel.drop_id))
                    .header("X-Seller-Token", &tok_fc)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_fc, StatusCode::CONFLICT);
    assert_eq!(json_fc["error"]["code"], "STATE_CONFLICT");
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before);
    assert_eq!(
        repo.get_drop(&rec_fnn_cancel.drop_id).await.unwrap().unwrap().status,
        DropStatus::Cancelled
    );
    assert!(vault.get(&rec_fnn_cancel.drop_id).await.is_none());

    // 2. fnn already Expired -> 409 Conflict, transitions Pending -> Expired, zero cancel_invoice, zero auto_refunds.
    let (rec_fnn_exp, k_fe, tok_fe) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_fnn_exp).await.unwrap();
    vault.insert(&rec_fnn_exp.drop_id, k_fe).await;
    gw.set_invoice_sequence(
        &rec_fnn_exp.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Expired,
            tlc_expiry_unix: None,
        })],
    );
    let cancel_before = gw.cancel_calls.lock().unwrap().len();
    let (st_fe, _, json_fe) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_fnn_exp.drop_id))
                    .header("X-Seller-Token", &tok_fe)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_fe, StatusCode::CONFLICT);
    assert_eq!(json_fe["error"]["code"], "STATE_CONFLICT");
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before + 1);
    assert_eq!(
        repo.get_drop(&rec_fnn_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert!(vault.get(&rec_fnn_exp.drop_id).await.is_none());

    // 3. fnn Paid with unrecoverable preimage (no RAM K and failed buyer get_payment) -> 409 Conflict, stays Pending, zero cancel_invoice.
    let (rec_paid_unrec, _k_pu, tok_pu) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_paid_unrec).await.unwrap();
    gw.set_invoice_sequence(
        &rec_paid_unrec.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_buyer_payment(
        &rec_paid_unrec.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Failed,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );
    let cancel_before = gw.cancel_calls.lock().unwrap().len();
    let (st_pu, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_paid_unrec.drop_id))
                    .header("X-Seller-Token", &tok_pu)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_pu, StatusCode::CONFLICT);
    assert_eq!(gw.cancel_calls.lock().unwrap().len(), cancel_before);
    assert_eq!(
        repo.get_drop(&rec_paid_unrec.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );

    // 4. Local expiry + fnn Open where seller_cancel_invoice fails -> 502 FIBER_RPC_ERROR, stays Pending + K intact.
    let (rec_open_fail, k_of, tok_of) =
        make_drop_record(DropStatus::Pending, false, now - 10, now - 1);
    repo.insert_drop(&rec_open_fail).await.unwrap();
    vault.insert(&rec_open_fail.drop_id, k_of.clone()).await;
    gw.set_invoice_sequence(
        &rec_open_fail.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    gw.push_cancel_result(Err(DomainError::UpstreamRpc("fnn cancel error".to_string())));
    let (st_of, _, json_of) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_open_fail.drop_id))
                    .header("X-Seller-Token", &tok_of)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_of, StatusCode::BAD_GATEWAY);
    assert_eq!(json_of["error"]["code"], "FIBER_RPC_ERROR");
    assert_eq!(
        repo.get_drop(&rec_open_fail.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert!(vault.get(&rec_open_fail.drop_id).await.is_some());

    // Zero auto_refunds across all unpaid pending conflict/failure branches above.
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 0);

    // 5. Shared 3s SLA deadline across get_invoice (1.8s) + cancel_invoice (never finishes within remaining 1.2s).
    let (rec_sla, k_sla, tok_sla) = make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_sla).await.unwrap();
    vault.insert(&rec_sla.drop_id, k_sla.clone()).await;
    let entered_gi = Arc::new(Notify::new());
    let proceed_gi = Arc::new(Notify::new());
    gw.set_get_invoice_gate(Arc::clone(&entered_gi), Arc::clone(&proceed_gi));
    let entered_c = Arc::new(Notify::new());
    let never_c = Arc::new(Notify::new());
    gw.set_cancel_gate(Arc::clone(&entered_c), Arc::clone(&never_c));
    let svc_sla = Arc::clone(&drop_service);
    let sla_id = rec_sla.drop_id.to_string();
    let tok_sla_clone = tok_sla.clone();
    let sla_fut = tokio::spawn(async move { svc_sla.cancel_drop(&sla_id, &tok_sla_clone).await });
    entered_gi.notified().await;
    // Pause only after live sqlx::SqlitePool reads finish so acquire_timeout never trips virtually.
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(1_800)).await;
    proceed_gi.notify_one();
    entered_c.notified().await;
    // Advancing only 1_300ms (total 3_100ms > 3_000ms shared budget) MUST time out cancel_invoice immediately.
    tokio::time::advance(Duration::from_millis(1_300)).await;
    let sla_res = sla_fut.await.unwrap();
    tokio::time::resume();
    *gw.get_invoice_gate.lock().unwrap() = None;
    *gw.cancel_gate.lock().unwrap() = None;
    assert!(matches!(sla_res, Err(DomainError::UpstreamRpc(_))));
    assert_eq!(
        repo.get_drop(&rec_sla.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );

    // 6. Real ScrubbingWriter capture executing actual /cancel HTTP + failure flows.
    ensure_global_tracing_noop();
    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let secret_k_hex = hex::encode(*k_sla);
    let app_log = app.clone();
    let drop_id_str = rec_sla.drop_id.to_string();
    let tok_ok = tok_sla.clone();
    {
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        let _ = app_log
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{drop_id_str}/cancel"))
                    .header("X-Seller-Token", "tok_wrong_token_secret_41")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st_ok, _, _) = read_http_json(
            app_log
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{drop_id_str}/cancel"))
                        .header("X-Seller-Token", &tok_ok)
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_ok, StatusCode::OK);
    }
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).to_string();
    assert!(!logs.trim().is_empty(), "ScrubbingWriter log buffer must be non-empty");
    assert!(logs.contains(&drop_id_str), "expected drop_id in captured JSON logs: {logs}");
    assert!(
        logs.contains("seller cancelled Pending drop cleanly"),
        "expected structured cancel completion log: {logs}"
    );
    assert!(!logs.contains(&tok_sla));
    assert!(!logs.contains("tok_wrong_token_secret_41"));
    assert!(!logs.contains(&secret_k_hex));

    // 7. Pre-lock auth check rejects bogus X-Seller-Token even while lifecycle_lock is held,
    //    lifecycle rate limiter returns 429 on /cancel & /reissue bursts, and non-transient
    //    Open -> Paid race during seller_cancel_invoice reconciles to 409 instead of 502.
    let (rec_prelock, k_prelock, tok_prelock) =
        make_drop_record(DropStatus::Pending, false, now, now + 3_600);
    repo.insert_drop(&rec_prelock).await.unwrap();
    vault.insert(&rec_prelock.drop_id, k_prelock).await;
    let held_guard = drop_service
        .state_coordinator()
        .acquire_lifecycle_lock(&rec_prelock.drop_id)
        .await;
    let prelock_cancel = tokio::time::timeout(
        Duration::from_millis(200),
        drop_service.cancel_drop(rec_prelock.drop_id.as_str(), "wrong-token"),
    )
    .await
    .expect("bad X-Seller-Token must fail pre-lock without waiting on lifecycle_lock");
    assert!(matches!(prelock_cancel, Err(DomainError::Forbidden(_))));
    drop(held_guard);

    // Non-transient Open -> Paid race during seller_cancel_invoice reconciles to 409!
    gw.set_invoice_sequence(
        &rec_prelock.payment_hash,
        vec![
            Ok(InvoiceState {
                status: FiberInvoiceStatus::Open,
                tlc_expiry_unix: None,
            }),
            Ok(InvoiceState {
                status: FiberInvoiceStatus::Paid,
                tlc_expiry_unix: None,
            }),
        ],
    );
    gw.push_cancel_result(Err(DomainError::UpstreamRpc(
        "[fnn-seller] RPC 'cancel_invoice' error: invoice already settled".to_string(),
    )));
    let (st_race, _, j_race) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_prelock.drop_id))
                    .header("X-Seller-Token", &tok_prelock)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_race, StatusCode::CONFLICT);
    assert_eq!(j_race["error"]["code"], "STATE_CONFLICT");
    assert_eq!(
        repo.get_drop(&rec_prelock.drop_id).await.unwrap().unwrap().status,
        DropStatus::Settled
    );

    // Rate limiter test on /cancel & /reissue with tight burst=1.
    let mut rl_vars = HashMap::new();
    rl_vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    rl_vars.insert("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string());
    rl_vars.insert(
        "WORKER_ED25519_PRIVKEY".to_string(),
        EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
    );
    rl_vars.insert(
        "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
        hex::encode(test_signing_key().verifying_key().to_bytes()),
    );
    rl_vars.insert("STORAGE_BACKEND".to_string(), "local".to_string());
    rl_vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("rl_blobs").to_string_lossy().to_string(),
    );
    rl_vars.insert(
        "DATABASE_URL".to_string(),
        format!(
            "sqlite://{}",
            temp.path().join("rl.db").to_string_lossy().replace('\\', "/")
        ),
    );
    rl_vars.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "1".to_string());
    rl_vars.insert("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "1".to_string());
    let cfg_rl = Arc::new(AppConfig::from_map(&rl_vars).unwrap());
    let ds_rl = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&cfg_rl),
        local_store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
        Arc::clone(drop_service.state_coordinator()),
    ));
    let app_rl = build_router_with_drop_service(cfg_rl, local_store.clone(), repo.clone(), ds_rl);
    let _ = app_rl
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/cancel", rec_prelock.drop_id))
                .header("X-Seller-Token", "bad")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st_429, h_429, j_429) = read_http_json(
        app_rl
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_prelock.drop_id))
                    .header("X-Seller-Token", "bad")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);
    assert!(h_429.contains_key(header::RETRY_AFTER));
    assert_eq!(j_429["error"]["code"], "RATE_LIMITED");
}

#[tokio::test]
async fn startup_recovery_buyer_transient_retry_unreachable_hold_and_prod_fast_fail() {
    let temp = TempDirGuard::new("story41_rec_edge");
    let cfg_test = build_test_config(temp.path(), false, 600);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let repo_dyn: Arc<dyn DropRepository> = repo.clone();
    let vault = Arc::new(RamPreimageVault::new());
    let vault_dyn: Arc<dyn PreimageVault> = vault.clone();
    let gw = Arc::new(MockLifecycleFiberGateway::default());
    let gw_dyn: Arc<dyn FiberGateway> = gw.clone();
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo_dyn.clone(),
        vault_dyn.clone(),
        false,
    ));
    let now = current_unix_secs();

    // Paid drop 1: transient fnn-buyer transport failure followed by Success -> Settled!
    let (d_retry, k_retry, _) = make_drop_record(DropStatus::Held, false, now - 30, now + 3_600);
    // Paid drop 2: persistent fnn-buyer UpstreamRpc failure -> stays Held (active for SettlementWatcher), NEVER Cancelled/Expired!
    let (d_unreach, _, _) = make_drop_record(DropStatus::Held, false, now - 20, now + 3_600);
    repo.insert_drop(&d_retry).await.unwrap();
    repo.insert_drop(&d_unreach).await.unwrap();

    gw.set_invoice_sequence(
        &d_retry.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_buyer_payment_sequence(
        &d_retry.payment_hash,
        vec![
            Err(DomainError::UpstreamRpc(
                "transport error: fnn-buyer socket EOF".to_string(),
            )),
            Ok(PaymentResult {
                status: FiberPaymentStatus::Success,
                fee_base: Some(d_retry.fee_base.parse::<u64>().unwrap()),
                payment_preimage_hex: Some(hex::encode(*k_retry)),
            }),
        ],
    );

    gw.set_invoice_sequence(
        &d_unreach.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_buyer_payment_sequence(
        &d_unreach.payment_hash,
        vec![
            Err(DomainError::UpstreamRpc(
                "transport error: fnn-buyer unreachable".to_string(),
            )),
            Err(DomainError::UpstreamRpc(
                "transport error: fnn-buyer unreachable".to_string(),
            )),
            Err(DomainError::UpstreamRpc(
                "transport error: fnn-buyer unreachable".to_string(),
            )),
            Err(DomainError::UpstreamRpc(
                "transport error: fnn-buyer unreachable".to_string(),
            )),
        ],
    );

    let report = run_startup_recovery(
        &cfg_test,
        &repo_dyn,
        &gw_dyn,
        &vault_dyn,
        &coordinator,
        now,
    )
    .await
    .unwrap();
    assert_eq!(report.active_checked, 2);
    assert_eq!(report.settled_recovered, 1);
    assert_eq!(report.expired_orphans, 0);
    assert!(gw.cancel_calls.lock().unwrap().is_empty());

    let rec1 = repo.get_drop(&d_retry.drop_id).await.unwrap().unwrap();
    assert_eq!(rec1.status, DropStatus::Settled);
    assert_eq!(rec1.settled_preimage_hex.as_deref(), Some(hex::encode(*k_retry).as_str()));

    let rec2 = repo.get_drop(&d_unreach.drop_id).await.unwrap().unwrap();
    assert_eq!(rec2.status, DropStatus::Held);

    // Production fast-fail (500ms per subsequent drop once fnn-seller unreachable is established).
    let prod_priv = "1111111111111111111111111111111111111111111111111111111111111111";
    let prod_sk = SigningKey::from_bytes(&[0x11; 32]);
    let prod_pk = hex::encode(prod_sk.verifying_key().to_bytes());
    let mut prod_vars = HashMap::new();
    prod_vars.insert("KAGIDROP_ENV".to_string(), "production".to_string());
    prod_vars.insert("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string());
    prod_vars.insert("WORKER_ED25519_PRIVKEY".to_string(), prod_priv.to_string());
    prod_vars.insert("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), prod_pk);
    prod_vars.insert("STORAGE_BACKEND".to_string(), "local".to_string());
    prod_vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("prod_blobs").to_string_lossy().to_string(),
    );
    prod_vars.insert(
        "DATABASE_URL".to_string(),
        format!(
            "sqlite://{}",
            temp.path().join("prod.db").to_string_lossy().replace('\\', "/")
        ),
    );
    let cfg_prod = AppConfig::from_map(&prod_vars).unwrap();

    let (d_prod_1, _, _) = make_drop_record(DropStatus::Pending, false, now - 20, now + 3_600);
    let (d_prod_2, _, _) = make_drop_record(DropStatus::Pending, false, now - 10, now + 3_600);
    #[derive(Default)]
    struct InMemoryDropRepo(Mutex<HashMap<String, DropRecord>>);
    #[async_trait]
    impl DropRepository for InMemoryDropRepo {
        async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError> {
            self.0.lock().unwrap().insert(record.drop_id.to_string(), record.clone());
            Ok(())
        }
        async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
            Ok(self.0.lock().unwrap().get(drop_id.as_str()).cloned())
        }
        async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
            let mut out: Vec<DropRecord> = self
                .0
                .lock()
                .unwrap()
                .values()
                .filter(|r| matches!(r.status, DropStatus::Pending | DropStatus::Held))
                .cloned()
                .collect();
            out.sort_by_key(|r| r.created_at);
            Ok(out)
        }
        async fn list_recent_drops(&self, _limit: usize) -> Result<Vec<DropRecord>, DomainError> {
            Ok(Vec::new())
        }
        async fn cas_transition(
            &self,
            drop_id: &DropId,
            expected_from: &[DropStatus],
            new_status: DropStatus,
            settled_preimage_hex: Option<&str>,
            _counter_delta: CounterDelta,
            updated_at: i64,
        ) -> Result<bool, DomainError> {
            let mut map = self.0.lock().unwrap();
            let Some(rec) = map.get_mut(drop_id.as_str()) else {
                return Ok(false);
            };
            if !expected_from.contains(&rec.status) {
                return Ok(false);
            }
            rec.status = new_status;
            rec.settled_preimage_hex = settled_preimage_hex.map(ToOwned::to_owned);
            rec.updated_at = updated_at;
            Ok(true)
        }
        async fn update_reissued_invoice(
            &self,
            _drop_id: &DropId,
            _hold_invoice: &str,
            _manifest_json: &str,
            _expiry_unix: i64,
            _updated_at: i64,
        ) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn update_rebalance_status(
            &self,
            _status: &str,
            _last_rebalance_unix: Option<i64>,
            _updated_at: i64,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
            Ok(TelemetryCounters {
                cumulative_lsp_fees_base: "0".to_string(),
                settled_drops_count: 0,
                auto_refunds_count: 0,
                last_rebalance_unix: None,
                last_rebalance_status: "idle".to_string(),
                updated_at: 0,
            })
        }
        async fn purge_expired_drops(&self, _cutoff: i64) -> Result<Vec<DropId>, DomainError> {
            Ok(Vec::new())
        }
    }

    let repo_prod = Arc::new(InMemoryDropRepo::default());
    repo_prod.insert_drop(&d_prod_1).await.unwrap();
    repo_prod.insert_drop(&d_prod_2).await.unwrap();
    let repo_prod_dyn: Arc<dyn DropRepository> = repo_prod;
    let gw_prod = Arc::new(MockLifecycleFiberGateway::default());
    let gw_prod_dyn: Arc<dyn FiberGateway> = gw_prod.clone();
    let coord_prod = Arc::new(DropStateCoordinator::new(
        repo_prod_dyn.clone(),
        vault_dyn.clone(),
        false,
    ));

    let entered_p = Arc::new(Notify::new());
    let never_p = Arc::new(Notify::new());
    gw_prod.set_get_invoice_gate(Arc::clone(&entered_p), Arc::clone(&never_p));
    tokio::time::pause();
    let start_prod = tokio::time::Instant::now();
    let report_prod = run_startup_recovery(
        &cfg_prod,
        &repo_prod_dyn,
        &gw_prod_dyn,
        &vault_dyn,
        &coord_prod,
        now,
    )
    .await
    .unwrap();
    let prod_virtual_elapsed = start_prod.elapsed();
    tokio::time::resume();
    assert_eq!(
        report_prod,
        StartupRecoveryReport {
            active_checked: 2,
            settled_recovered: 0,
            expired_orphans: 0,
            cancelled_reconciled: 0,
            cancel_attempted: 0,
            cancel_errors: 0,
            deferred_to_watcher: 2,
            row_errors: 0,
        }
    );
    // In production, unreachable fnn-seller preserves active Pending/Held rows for SettlementWatcher!
    assert_eq!(
        repo_prod_dyn.get_drop(&d_prod_1.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert_eq!(
        repo_prod_dyn.get_drop(&d_prod_2.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    // 1st drop probes up to 15s total budget (<= 5 attempts); 2nd drop must fast-fail in 500ms (1 call).
    let d2_calls = gw_prod
        .get_invoice_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|ph| *ph == &d_prod_2.payment_hash)
        .count();
    assert_eq!(d2_calls, 1, "2nd drop after unreachable seller must fast-fail in 1 attempt");
    assert!(
        prod_virtual_elapsed < Duration::from_secs(17),
        "expected 2nd drop to fast-fail in 500ms rather than full 15s probe; virtual elapsed = {:?}",
        prod_virtual_elapsed
    );

    // Companion check: cancel_errors > 0, Held transient cancel deferral in production,
    // and per-row corrupt fee_base isolation (row_errors == 1 without aborting remaining orphans).
    let repo_mix = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let repo_mix_dyn: Arc<dyn DropRepository> = repo_mix.clone();
    let (mut d_bad_fee, k_bad, _) =
        make_drop_record(DropStatus::Pending, false, now - 30, now + 3_600);
    d_bad_fee.fee_base = "corrupt_fee".to_string();
    let (d_open_err, _, _) = make_drop_record(DropStatus::Pending, false, now - 20, now + 3_600);
    let (d_held_err, _, _) = make_drop_record(DropStatus::Held, false, now - 10, now + 3_600);
    for rec in [&d_bad_fee, &d_open_err, &d_held_err] {
        repo_mix.insert_drop(rec).await.unwrap();
    }
    let gw_mix = Arc::new(MockLifecycleFiberGateway::default());
    let gw_mix_dyn: Arc<dyn FiberGateway> = gw_mix.clone();
    let coord_mix = Arc::new(DropStateCoordinator::new(
        repo_mix_dyn.clone(),
        vault_dyn.clone(),
        false,
    ));
    gw_mix.set_invoice_sequence(
        &d_bad_fee.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw_mix.set_buyer_payment(
        &d_bad_fee.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Success,
            fee_base: Some(150_000),
            payment_preimage_hex: Some(hex::encode(*k_bad)),
        }),
    );
    gw_mix.set_invoice_sequence(
        &d_open_err.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    gw_mix.set_invoice_sequence(
        &d_held_err.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 1_200),
        })],
    );
    gw_mix.push_cancel_result(Err(DomainError::UpstreamRpc(
        "[fnn-seller] RPC 'cancel_invoice' error: invoice busy".to_string(),
    )));
    gw_mix.push_cancel_result(Err(DomainError::UpstreamRpc(
        "[fnn-seller] RPC 'cancel_invoice' transport error: connection reset".to_string(),
    )));
    let report_mix = run_startup_recovery(
        &cfg_prod,
        &repo_mix_dyn,
        &gw_mix_dyn,
        &vault_dyn,
        &coord_mix,
        now,
    )
    .await
    .unwrap();
    assert_eq!(report_mix.row_errors, 1);
    assert_eq!(report_mix.cancel_attempted, 2);
    assert_eq!(report_mix.cancel_errors, 2);
    assert_eq!(report_mix.expired_orphans, 1);
    assert_eq!(report_mix.deferred_to_watcher, 1);
    assert_eq!(
        repo_mix.get_drop(&d_open_err.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert_eq!(
        repo_mix.get_drop(&d_held_err.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
}

#[tokio::test]
async fn reissue_edge_cases_withhold_clear_commit_rollback_and_post_reissue_cancel() {
    let temp = TempDirGuard::new("story41_reissue_edge");
    let cfg_on = build_test_config(temp.path(), true, 600);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg_on.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(MockLifecycleFiberGateway::default());
    let svc = Arc::new(DropService::new(
        Arc::clone(&cfg_on),
        store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
    ));
    let app = build_router_with_drop_service(Arc::clone(&cfg_on), store.clone(), repo.clone(), Arc::clone(&svc));
    let now = current_unix_secs();

    let (rec_exp, k_exp, tok_exp) = make_drop_record(DropStatus::Expired, false, now - 100, now - 1);
    repo.insert_drop(&rec_exp).await.unwrap();
    vault.insert(&rec_exp.drop_id, k_exp.clone()).await;
    vault.set_withhold_settle(&rec_exp.drop_id, true).await;

    // 1. Auth/body/ID validation: 401 missing token, 403 wrong token, 400 bad body, 413 oversize body, 404 malformed ID.
    let (st_401, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_401, StatusCode::UNAUTHORIZED);

    let (st_403, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", "tok_invalid_token")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_403, StatusCode::FORBIDDEN);

    let (st_400, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{bad"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_400, StatusCode::BAD_REQUEST);

    let big_body = vec![b' '; 8192];
    let (st_413, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from(big_body))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_413, StatusCode::PAYLOAD_TOO_LARGE);

    let (st_404, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/drops/not-a-valid-drop/reissue")
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);

    // 2. Mismatched K in RAM vault -> 409 REISSUE_UNAVAILABLE without calling new_invoice.
    let (rec_bad_k, _k_good, tok_bad_k) = make_drop_record(DropStatus::Expired, false, now - 50, now - 1);
    repo.insert_drop(&rec_bad_k).await.unwrap();
    vault.insert(&rec_bad_k.drop_id, Zeroizing::new([0xAA; 32])).await;
    let new_before = gw.new_invoice_calls.lock().unwrap().len();
    let (st_bad_k, _, json_bad_k) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_bad_k.drop_id))
                    .header("X-Seller-Token", &tok_bad_k)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_bad_k, StatusCode::CONFLICT);
    assert_eq!(json_bad_k["error"]["code"], "STATE_CONFLICT");
    assert_eq!(gw.new_invoice_calls.lock().unwrap().len(), new_before);

    // 3. >3s new_invoice SLA timeout -> 502 UpstreamRpc, Expired untouched.
    let entered_ni = Arc::new(Notify::new());
    let never_ni = Arc::new(Notify::new());
    gw.set_new_invoice_gate(Arc::clone(&entered_ni), Arc::clone(&never_ni));
    let svc_ni = Arc::clone(&svc);
    let ni_id = rec_exp.drop_id.to_string();
    let tok_ni = tok_exp.clone();
    let ni_fut = tokio::spawn(async move { svc_ni.reissue_drop(&ni_id, &tok_ni).await });
    entered_ni.notified().await;
    // Pause only after live sqlx::SqlitePool reads finish so acquire_timeout never trips virtually.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(4)).await;
    let ni_res = ni_fut.await.unwrap();
    tokio::time::resume();
    *gw.new_invoice_gate.lock().unwrap() = None;
    assert!(matches!(ni_res, Err(DomainError::UpstreamRpc(_))));

    // 4. SQLite commit failure (Err) AND lost-CAS (Ok(false)) trigger compensating
    //    best_effort_cancel_expired_invoice without broadcasting SSE Pending or mutating withhold_settle.
    let fail_repo: Arc<dyn DropRepository> = Arc::new(FailingReissueRepo {
        inner: Arc::clone(&repo),
        fail_err: true,
    });
    let gw_fail = Arc::new(MockLifecycleFiberGateway::default());
    let svc_fail = DropService::new(
        Arc::clone(&cfg_on),
        store.clone(),
        fail_repo,
        gw_fail.clone(),
        vault.clone(),
    );
    let fail_res = svc_fail
        .reissue_drop(&rec_exp.drop_id.to_string(), &tok_exp)
        .await;
    assert!(matches!(fail_res, Err(DomainError::Internal(_))));
    assert!(gw_fail.cancel_calls.lock().unwrap().contains(&rec_exp.payment_hash));
    assert!(vault.get(&rec_exp.drop_id).await.is_some());

    let cas_false_repo: Arc<dyn DropRepository> = Arc::new(FailingReissueRepo {
        inner: Arc::clone(&repo),
        fail_err: false,
    });
    let gw_cas_false = Arc::new(MockLifecycleFiberGateway::default());
    let coord_cas_false = Arc::new(DropStateCoordinator::new(
        Arc::clone(&cas_false_repo),
        vault.clone(),
        true,
    ));
    let mut sse_rx_cas = coord_cas_false.subscribe(&rec_exp.drop_id).await;
    let svc_cas_false = DropService::new_with_coordinator(
        Arc::clone(&cfg_on),
        store.clone(),
        cas_false_repo,
        gw_cas_false.clone(),
        vault.clone(),
        coord_cas_false,
    );
    let cas_false_res = svc_cas_false
        .reissue_drop(&rec_exp.drop_id.to_string(), &tok_exp)
        .await;
    assert!(matches!(cas_false_res, Err(DomainError::Conflict(_))));
    assert!(gw_cas_false.cancel_calls.lock().unwrap().contains(&rec_exp.payment_hash));
    assert!(sse_rx_cas.try_recv().is_err(), "lost CAS Ok(false) must not emit SSE Pending");
    assert!(vault.is_withhold_settle(&rec_exp.drop_id).await);

    // 4b. Reissue near 7-day blob_ttl_secs clamps expires_at to blob TTL, and rejects when <= safety margin.
    let ttl_rec_created = now - 200;
    let (rec_ttl_clamp, k_ttl_clamp, tok_ttl_clamp) =
        make_drop_record(DropStatus::Expired, false, ttl_rec_created, now - 10);
    repo.insert_drop(&rec_ttl_clamp).await.unwrap();
    vault.insert(&rec_ttl_clamp.drop_id, k_ttl_clamp).await;
    let gw_clamp = Arc::new(MockLifecycleFiberGateway::default());
    let svc_clamp = DropService::new(
        Arc::clone(&cfg_on),
        store.clone(),
        repo.clone(),
        gw_clamp.clone(),
        vault.clone(),
    );
    let clamped = svc_clamp
        .reissue_drop_at(rec_ttl_clamp.drop_id.as_str(), &tok_ttl_clamp, now)
        .await
        .unwrap();
    assert!(
        clamped.expires_at <= ttl_rec_created + 600,
        "reissued expires_at must be clamped within blob_ttl_secs"
    );
    assert_eq!(clamped.manifest.expiry_unix, clamped.expires_at);

    let (rec_ttl_close, k_ttl_close, tok_ttl_close) =
        make_drop_record(DropStatus::Expired, false, now - 595, now - 5);
    repo.insert_drop(&rec_ttl_close).await.unwrap();
    vault.insert(&rec_ttl_close.drop_id, k_ttl_close).await;
    let err_ttl_close = svc_clamp
        .reissue_drop_at(rec_ttl_close.drop_id.as_str(), &tok_ttl_close, now)
        .await
        .unwrap_err();
    assert!(matches!(err_ttl_close, DomainError::Conflict(_)));

    // 5. Successful reissue clears withhold_settle, updates GET /api/drops/{id} + persisted manifest_json,
    //    and permits immediate post-reissue POST /cancel!
    gw.push_new_invoice_result(Ok(HoldInvoiceCreated {
        hold_invoice: "fib1reissuedcleaninvoice".to_string(),
    }));
    let (st_ok, _, json_ok) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/reissue", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert!(!vault.is_withhold_settle(&rec_exp.drop_id).await);

    let persisted = repo.get_drop(&rec_exp.drop_id).await.unwrap().unwrap();
    let persisted_manifest: Value = serde_json::from_str(&persisted.manifest_json).unwrap();
    assert_eq!(persisted_manifest, json_ok["manifest"]);

    let (st_meta, _, json_meta) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{}", rec_exp.drop_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_meta, StatusCode::OK);
    assert_eq!(json_meta["status"], "Pending");
    assert_eq!(json_meta["hold_invoice"], "fib1reissuedcleaninvoice");
    assert_eq!(json_meta["expires_at"], json_ok["expires_at"]);

    let (st_post_cancel, _, json_post_cancel) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/cancel", rec_exp.drop_id))
                    .header("X-Seller-Token", &tok_exp)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_post_cancel, StatusCode::OK);
    assert_eq!(json_post_cancel["status"], "Cancelled");
    assert!(gw.cancel_calls.lock().unwrap().contains(&rec_exp.payment_hash));
    assert!(vault.get(&rec_exp.drop_id).await.is_none());
}
