use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use ed25519_dalek::SigningKey;
use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock, watch};
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use zeroize::Zeroizing;

use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::{build_router_with_drop_service, build_router_with_storage};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::logging::ScrubbingWriter;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::drop_service::DropService;
use kagidrop_api::application::state_coordinator::DropStateCoordinator;
use kagidrop_api::domain::attest::{AttestInput, attest_and_encrypt};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus, HoldInvoiceCreated,
    HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult, StorageBackend,
};
use kagidrop_api::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::settlement_watcher::{
    DEFAULT_SETTLEMENT_POLL_INTERVAL, SettlementWatcher,
};
use kagidrop_api::workers::ttl_sweeper::TtlSweeper;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kagidrop_{prefix}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("failed to create temp test directory");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildKillGuard(Option<Child>);

impl ChildKillGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn test_signing_key() -> SigningKey {
    SigningKey::from_bytes(
        &hex::decode(EXAMPLE_WORKER_PRIVKEY_HEX)
            .unwrap()
            .try_into()
            .unwrap(),
    )
}

fn build_test_config(
    base_dir: &std::path::Path,
    buyer_rpc_url: &str,
    seller_rpc_url: &str,
    demo_pay_per_min: u32,
    demo_pay_burst: u32,
    safety_margin_secs: u64,
    can_reissue: bool,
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
    vars.insert("FNN_BUYER_RPC_URL".to_string(), buyer_rpc_url.to_string());
    vars.insert("FNN_LSP_RPC_URL".to_string(), seller_rpc_url.to_string());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), seller_rpc_url.to_string());
    vars.insert(
        "RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(),
        demo_pay_per_min.to_string(),
    );
    vars.insert(
        "RATE_LIMIT_DEMO_PAY_BURST".to_string(),
        demo_pay_burst.to_string(),
    );
    vars.insert(
        "SETTLE_SAFETY_MARGIN_SECS".to_string(),
        safety_margin_secs.to_string(),
    );
    vars.insert(
        "ENABLE_HOLD_INVOICE_REISSUE".to_string(),
        can_reissue.to_string(),
    );
    vars.insert("BLOB_TTL_SECS".to_string(), "3600".to_string());
    Arc::new(AppConfig::from_map(&vars).expect("valid test config"))
}

fn make_sample_png_bytes() -> Vec<u8> {
    let mut img = RgbaImage::new(16, 16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 16) as u8, (y * 16) as u8, 220, 255]);
    }
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(&img, 16, 16, ExtendedColorType::Rgba8)
        .unwrap();
    buf
}

fn make_drop_record(
    status: DropStatus,
    net_udt_base: u64,
    created_at: i64,
    expiry_unix: i64,
) -> (DropRecord, Zeroizing<[u8; 32]>) {
    let drop_id = DropId::new();
    let png = make_sample_png_bytes();
    let attest = attest_and_encrypt(
        AttestInput {
            drop_id: drop_id.clone(),
            filename: "deliverable.png".to_string(),
            plaintext_buf: Zeroizing::new(png),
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

    let record = DropRecord {
        drop_id: drop_id.clone(),
        is_demo: true,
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

    (record, attest.preimage_k)
}

async fn read_http_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1_048_576)
        .await
        .unwrap();
    let val: Value = serde_json::from_slice(&bytes).unwrap();
    (status, val)
}

#[derive(Debug, Clone)]
struct SseFrame {
    event: String,
    data: String,
}

async fn next_sse_frame(
    resp: &mut reqwest::Response,
    buf: &mut String,
    timeout: Duration,
) -> Option<SseFrame> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(idx) = buf.find("\n\n") {
            let block = buf[..idx].to_string();
            *buf = buf[idx + 2..].to_string();
            let mut event = "message".to_string();
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if let Some(ev) = line.strip_prefix("event:") {
                    event = ev.trim().to_string();
                } else if let Some(d) = line.strip_prefix("data:") {
                    data_lines.push(d.trim_start().to_string());
                }
            }
            if !data_lines.is_empty() {
                return Some(SseFrame {
                    event,
                    data: data_lines.join("\n"),
                });
            }
            continue;
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = deadline - now;
        match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let normalized = String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
                buf.push_str(&normalized);
            }
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return None,
        }
    }
}

/// Configurable mock Fiber gateway supporting RPC barrier gates, scripted invoice sequences,
/// `send_payment` capture, and `get_payment` recovery verification.
#[derive(Default)]
struct ScriptedFiberGateway {
    send_payment_calls: Mutex<Vec<(String, u64, u64)>>,
    send_payment_results: Mutex<VecDeque<Result<PaymentResult, DomainError>>>,
    send_payment_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    get_payment_results: Mutex<HashMap<String, Result<PaymentResult, DomainError>>>,
    get_payment_calls: AtomicUsize,
    get_payment_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    invoice_sequences: Mutex<HashMap<String, VecDeque<Result<InvoiceState, DomainError>>>>,
    default_invoice_state: Mutex<Option<InvoiceState>>,
    get_invoice_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    settle_calls: Mutex<Vec<(String, [u8; 32])>>,
    settle_results: Mutex<VecDeque<Result<(), DomainError>>>,
    settle_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    cancel_calls: Mutex<Vec<String>>,
    cancel_results: Mutex<VecDeque<Result<(), DomainError>>>,
    cancel_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl ScriptedFiberGateway {
    fn set_invoice_sequence(
        &self,
        payment_hash_hex: &str,
        seq: Vec<Result<InvoiceState, DomainError>>,
    ) {
        self.invoice_sequences
            .lock()
            .unwrap()
            .insert(payment_hash_hex.to_string(), seq.into());
    }

    fn set_send_payment_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.send_payment_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_send_payment_gate(&self) {
        *self.send_payment_gate.lock().unwrap() = None;
    }

    fn set_get_invoice_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.get_invoice_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_get_invoice_gate(&self) {
        *self.get_invoice_gate.lock().unwrap() = None;
    }

    fn set_settle_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.settle_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_settle_gate(&self) {
        *self.settle_gate.lock().unwrap() = None;
    }

    fn set_cancel_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.cancel_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_cancel_gate(&self) {
        *self.cancel_gate.lock().unwrap() = None;
    }

    fn push_send_payment_result(&self, res: Result<PaymentResult, DomainError>) {
        self.send_payment_results.lock().unwrap().push_back(res);
    }

    fn push_settle_result(&self, res: Result<(), DomainError>) {
        self.settle_results.lock().unwrap().push_back(res);
    }

    fn push_cancel_result(&self, res: Result<(), DomainError>) {
        self.cancel_results.lock().unwrap().push_back(res);
    }

    fn set_get_payment_result(
        &self,
        payment_hash_hex: &str,
        res: Result<PaymentResult, DomainError>,
    ) {
        self.get_payment_results
            .lock()
            .unwrap()
            .insert(payment_hash_hex.to_string(), res);
    }

    fn set_get_payment_gate(&self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        *self.get_payment_gate.lock().unwrap() = Some((entered, proceed));
    }

    fn clear_get_payment_gate(&self) {
        *self.get_payment_gate.lock().unwrap() = None;
    }
}

#[async_trait]
impl FiberGateway for ScriptedFiberGateway {
    async fn seller_new_hold_invoice(
        &self,
        params: HoldInvoiceParams,
    ) -> Result<HoldInvoiceCreated, DomainError> {
        Ok(HoldInvoiceCreated {
            hold_invoice: format!("fib1hold_{}", &params.payment_hash_hex[..12]),
        })
    }

    async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
        let gate = self.get_invoice_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        let mut seqs = self.invoice_sequences.lock().unwrap();
        if let Some(queue) = seqs.get_mut(payment_hash_hex) {
            if queue.len() > 1 {
                return queue.pop_front().unwrap();
            }
            if let Some(last) = queue.front() {
                return last.clone();
            }
        }
        Ok(self
            .default_invoice_state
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
        preimage: &Zeroizing<[u8; 32]>,
    ) -> Result<(), DomainError> {
        let gate = self.settle_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        self.settle_calls
            .lock()
            .unwrap()
            .push((payment_hash_hex.to_string(), **preimage));
        if let Some(res) = self.settle_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(())
    }

    async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
        let gate = self.cancel_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        self.cancel_calls
            .lock()
            .unwrap()
            .push(payment_hash_hex.to_string());
        if let Some(res) = self.cancel_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(())
    }

    async fn buyer_send_payment(
        &self,
        invoice: &str,
        max_fee_amount: u64,
        max_fee_rate: u64,
    ) -> Result<PaymentResult, DomainError> {
        let gate = self.send_payment_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        self.send_payment_calls
            .lock()
            .unwrap()
            .push((invoice.to_string(), max_fee_amount, max_fee_rate));
        if let Some(res) = self.send_payment_results.lock().unwrap().pop_front() {
            return res;
        }
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: None,
            payment_preimage_hex: None,
        })
    }

    async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
        let gate = self.get_payment_gate.lock().unwrap().clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
        }
        self.get_payment_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(res) = self
            .get_payment_results
            .lock()
            .unwrap()
            .get(payment_hash_hex)
            .cloned()
        {
            return res;
        }
        Err(DomainError::UpstreamRpc(
            "[fnn-buyer] payment not found".to_string(),
        ))
    }

    async fn node_health(&self) -> Vec<NodeHealth> {
        Vec::new()
    }

    async fn execute_reverse_rebalance(&self, _amount_udt_base: u64) -> Result<(), DomainError> {
        Ok(())
    }
}

/// Real HTTP JSON-RPC mock Fiber server (buyer + seller) used for `FnnRpcClient` & binary E2E tests.
#[derive(Default)]
struct HttpMockFnnState {
    captured_send_payment: Mutex<Vec<Value>>,
    captured_settle: Mutex<Vec<Value>>,
    captured_cancel: Mutex<Vec<Value>>,
    invoice_statuses: Mutex<HashMap<String, Value>>,
    payment_preimages: Mutex<HashMap<String, String>>,
    auto_receive_on_send: Mutex<bool>,
}

async fn handle_mock_buyer_rpc(
    AxumState(state): AxumState<Arc<HttpMockFnnState>>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let id = req.get("id").cloned().unwrap_or(json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result = match method {
        "send_payment" => {
            state
                .captured_send_payment
                .lock()
                .unwrap()
                .push(params.clone());
            if *state.auto_receive_on_send.lock().unwrap() {
                let mut invs = state.invoice_statuses.lock().unwrap();
                for val in invs.values_mut() {
                    if val.get("status").and_then(Value::as_str) == Some("Open") {
                        *val = json!({
                            "status": "Received",
                            "tlc_expiry_unix": current_unix_secs() + 3600
                        });
                    }
                }
            }
            json!({
                "payment_hash": format!("0x{}", "11".repeat(32)),
                "status": "Inflight",
                "fee": "0x0"
            })
        }
        "get_payment" => {
            let ph = params
                .get("payment_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches("0x")
                .to_ascii_lowercase();
            if let Some(pre) = state.payment_preimages.lock().unwrap().get(&ph).cloned() {
                json!({
                    "payment_hash": format!("0x{ph}"),
                    "status": "Success",
                    "fee": "0x10",
                    "payment_preimage": pre
                })
            } else {
                json!({
                    "payment_hash": format!("0x{ph}"),
                    "status": "Inflight",
                    "fee": "0x0"
                })
            }
        }
        _ => json!({}),
    };

    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
}

async fn handle_mock_seller_rpc(
    AxumState(state): AxumState<Arc<HttpMockFnnState>>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let id = req.get("id").cloned().unwrap_or(json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result = match method {
        "new_invoice" => {
            let ph = params
                .get("payment_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches("0x")
                .to_ascii_lowercase();
            state.invoice_statuses.lock().unwrap().insert(
                ph.clone(),
                json!({
                    "status": "Open"
                }),
            );
            json!({
                "invoice_address": format!("fib1hold_{}", &ph[..ph.len().min(12)]),
                "invoice": {
                    "currency": "Fibt"
                }
            })
        }
        "get_invoice" => {
            let ph = params
                .get("payment_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches("0x")
                .to_ascii_lowercase();
            state
                .invoice_statuses
                .lock()
                .unwrap()
                .get(&ph)
                .cloned()
                .unwrap_or_else(|| json!({ "status": "Open" }))
        }
        "settle_invoice" => {
            state.captured_settle.lock().unwrap().push(params.clone());
            let ph = params
                .get("payment_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches("0x")
                .to_ascii_lowercase();
            state
                .invoice_statuses
                .lock()
                .unwrap()
                .insert(ph, json!({ "status": "Paid" }));
            json!({})
        }
        "cancel_invoice" => {
            state.captured_cancel.lock().unwrap().push(params.clone());
            let ph = params
                .get("payment_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches("0x")
                .to_ascii_lowercase();
            state
                .invoice_statuses
                .lock()
                .unwrap()
                .insert(ph, json!({ "status": "Cancelled" }));
            json!({})
        }
        _ => json!({}),
    };

    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
}

async fn spawn_mock_fnn_servers(
    auto_receive_on_send: bool,
) -> (
    Arc<HttpMockFnnState>,
    String,
    String,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(HttpMockFnnState::default());
    *state.auto_receive_on_send.lock().unwrap() = auto_receive_on_send;

    let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let buyer_addr = buyer_listener.local_addr().unwrap();
    let buyer_app = Router::new()
        .route("/", post(handle_mock_buyer_rpc))
        .with_state(Arc::clone(&state));
    let buyer_handle = tokio::spawn(async move {
        axum::serve(buyer_listener, buyer_app).await.unwrap();
    });

    let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seller_addr = seller_listener.local_addr().unwrap();
    let seller_app = Router::new()
        .route("/", post(handle_mock_seller_rpc))
        .with_state(Arc::clone(&state));
    let seller_handle = tokio::spawn(async move {
        axum::serve(seller_listener, seller_app).await.unwrap();
    });

    (
        state,
        format!("http://{buyer_addr}"),
        format!("http://{seller_addr}"),
        buyer_handle,
        seller_handle,
    )
}

#[tokio::test]
async fn migration_0002_initializes_telemetry_singleton_and_ttl_sweeper_preserves_it() {
    let tmp = TempDirGuard::new("story32_m0002");
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = tmp.path().join("blobs");

    let repo = Arc::new(SqliteDropRepository::connect(&db_url).await.unwrap());
    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.cumulative_lsp_fees_base, "0");
    assert_eq!(counters.settled_drops_count, 0);
    assert_eq!(counters.auto_refunds_count, 0);
    assert_eq!(counters.last_rebalance_unix, None);
    assert_eq!(counters.last_rebalance_status, "Idle");
    assert!(counters.updated_at > 0);

    // Seed an active Settled drop and an expired Settled drop, increment counters via CAS,
    // and ensure TtlSweeper deletes only from `drops` while leaving `telemetry_counters` intact.
    let now = 2_000_000_000i64;
    let (expired_rec, k_exp) = make_drop_record(DropStatus::Pending, 10_000_000, now - 5_000, now + 10_000);
    let expected_fee = expired_rec.fee_base.parse::<u64>().unwrap();
    repo.insert_drop(&expired_rec).await.unwrap();
    assert!(
        repo.cas_transition(
            &expired_rec.drop_id,
            &[DropStatus::Pending],
            DropStatus::Settled,
            Some(&hex::encode(*k_exp)),
            kagidrop_api::domain::ports::CounterDelta::Settled {
                fee_base_delta: expected_fee,
            },
            now - 4_000,
        )
        .await
        .unwrap()
    );

    let local_store = Arc::new(LocalBlobStore::new(&blobs_dir));
    local_store.ensure_root_dir().await.unwrap();
    local_store
        .put_preview(&expired_rec.drop_id, b"pv".to_vec(), "image/webp")
        .await
        .unwrap();
    local_store
        .put_ciphertext(&expired_rec.drop_id, b"ct".to_vec())
        .await
        .unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    vault.insert(&expired_rec.drop_id, k_exp).await;

    let sweeper = TtlSweeper::new(
        repo.clone(),
        local_store,
        StorageBackend::Local,
        3_600,
    )
    .with_vault(vault.clone());
    let report = sweeper.sweep_once(now).await.unwrap();
    assert_eq!(report.purged_drop_ids, vec![expired_rec.drop_id.clone()]);
    assert!(repo.get_drop(&expired_rec.drop_id).await.unwrap().is_none());
    assert!(vault.is_empty().await);

    let counters_after = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters_after.cumulative_lsp_fees_base, expected_fee.to_string());
    assert_eq!(counters_after.settled_drops_count, 1);
    assert_eq!(counters_after.auto_refunds_count, 0);
}

#[tokio::test]
async fn post_demo_pay_validates_errors_rate_limit_single_flight_and_fnn_fee_bounds() {
    let tmp = TempDirGuard::new("story32_demo_pay");
    let (mock_fnn_state, buyer_url, seller_url, buyer_srv, seller_srv) =
        spawn_mock_fnn_servers(false).await;
    let cfg = build_test_config(tmp.path(), &buyer_url, &seller_url, 120, 30, 300, false);

    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());

    // 1. 503 SERVICE_UNAVAILABLE when drop_service is unwired
    let unwired_app = build_router_with_storage(Arc::clone(&cfg), store.clone(), repo.clone());
    let resp_503 = unwired_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/drops/kd_01J00000000000000000000000/demo-pay")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s503, j503) = read_http_json(resp_503).await;
    assert_eq!(s503, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(j503["error"]["code"], "SERVICE_UNAVAILABLE");

    // 2. Wire real FnnRpcClient against mock HTTP JSON-RPC servers for fee bound verification
    let real_fnn: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo.clone(),
        vault.clone(),
        false,
    ));
    let drop_service = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&cfg),
        store.clone(),
        repo.clone(),
        real_fnn,
        vault.clone(),
        Arc::clone(&coordinator),
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        store.clone(),
        repo.clone(),
        Arc::clone(&drop_service),
    );

    // 404 on malformed and missing drop_id
    for bad_id in ["not-valid-ulid", "kd_01J00000000000000000000000"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{bad_id}/demo-pay"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, j) = read_http_json(resp).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(j["error"]["code"], "NOT_FOUND");
    }

    // 404 on TTL-expired drop
    let now = current_unix_secs();
    let (ttl_expired_rec, _) = make_drop_record(DropStatus::Pending, 10_000_000, now - 4_000, now + 10_000);
    repo.insert_drop(&ttl_expired_rec).await.unwrap();
    let resp_ttl = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", ttl_expired_rec.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_ttl, j_ttl) = read_http_json(resp_ttl).await;
    assert_eq!(s_ttl, StatusCode::NOT_FOUND);
    assert_eq!(j_ttl["error"]["code"], "NOT_FOUND");

    // 400 INVALID_INPUT on invalid JSON or non-object JSON body
    let (pending_rec, pending_k) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&pending_rec).await.unwrap();
    vault.insert(&pending_rec.drop_id, pending_k).await;
    let expected_fee_base: u64 = pending_rec.fee_base.parse().unwrap();

    for bad_body in ["{not-json", "[]", "123"] {
        let resp_bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-pay", pending_rec.drop_id))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bad_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, j) = read_http_json(resp_bad).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(j["error"]["code"], "INVALID_INPUT");
    }

    // Happy path 202 {"status": "Inflight"} with `{}` body, plus exact Buyer fnn send_payment hex params
    let resp_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", pending_rec.drop_id))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp_ok.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert_eq!(
        resp_ok.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    let (s_ok, j_ok) = read_http_json(resp_ok).await;
    assert_eq!(s_ok, StatusCode::ACCEPTED);
    assert_eq!(j_ok, json!({"status": "Inflight"}));

    let captured = mock_fnn_state.captured_send_payment.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0]["invoice"], pending_rec.hold_invoice);
    assert_eq!(captured[0]["max_fee_rate"], "0x10");
    let expected_max_fee_hex = format!("0x{:x}", expected_fee_base + 1_000);
    assert_eq!(captured[0]["max_fee_amount"], expected_max_fee_hex);

    // Sequential duplicate demo-pay BEFORE Pending -> Held returns 409 ALREADY_INFLIGHT
    let resp_dup_inflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", pending_rec.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_dup1, j_dup1) = read_http_json(resp_dup_inflight).await;
    assert_eq!(s_dup1, StatusCode::CONFLICT);
    assert_eq!(j_dup1["error"]["code"], "ALREADY_INFLIGHT");
    assert_eq!(mock_fnn_state.captured_send_payment.lock().unwrap().len(), 1);

    // Transition Pending -> Held; sequential demo-pay AFTER Held returns 409 STATE_CONFLICT
    assert!(
        coordinator
            .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
                drop_id: pending_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Held,
                settled_preimage_hex: None,
                counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
                updated_at: now + 1,
            })
            .await
            .unwrap()
    );
    let resp_dup_held = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", pending_rec.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_dup2, j_dup2) = read_http_json(resp_dup_held).await;
    assert_eq!(s_dup2, StatusCode::CONFLICT);
    assert_eq!(j_dup2["error"]["code"], "STATE_CONFLICT");

    // Non-Pending terminal states & locally expired Pending -> 409 STATE_CONFLICT
    for status in [DropStatus::Settled, DropStatus::Cancelled, DropStatus::Expired] {
        let (rec, _) = make_drop_record(status, 10_000_000, now, now + 3_600);
        repo.insert_drop(&rec).await.unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-pay", rec.drop_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, j) = read_http_json(resp).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(j["error"]["code"], "STATE_CONFLICT");
    }

    let (inv_expired_rec, _) = make_drop_record(DropStatus::Pending, 10_000_000, now - 10, now - 1);
    repo.insert_drop(&inv_expired_rec).await.unwrap();
    let resp_inv_exp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", inv_expired_rec.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_ie, j_ie) = read_http_json(resp_inv_exp).await;
    assert_eq!(s_ie, StatusCode::CONFLICT);
    assert_eq!(j_ie["error"]["code"], "STATE_CONFLICT");

    // 429 RATE_LIMITED with Retry-After: 5 when demo-pay burst is exhausted
    let rl_cfg = build_test_config(tmp.path(), &buyer_url, &seller_url, 1, 2, 300, false);
    let rl_app = build_router_with_drop_service(rl_cfg, store, repo, drop_service);
    // 4. Oversized body (> 4 KiB) returns 413 when allowed, and 429 BEFORE reading body when rate-limited.
    let oversized_body = vec![b' '; 5 * 1024];
    let resp_413 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/drops/kd_01J00000000000000000000000/demo-pay")
                .header("x-forwarded-for", "203.0.113.88")
                .body(Body::from(oversized_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    let (s413, j413) = read_http_json(resp_413).await;
    assert_eq!(s413, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(j413["error"]["code"], "PAYLOAD_TOO_LARGE");

    for _ in 0..2 {
        let resp = rl_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/drops/kd_01J00000000000000000000000/demo-pay")
                    .header("x-forwarded-for", "203.0.113.42")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
    let resp_429 = rl_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/drops/kd_01J00000000000000000000000/demo-pay")
                .header("x-forwarded-for", "203.0.113.42")
                .body(Body::from(oversized_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_429.headers().get(header::RETRY_AFTER).unwrap(), "5");
    let (s429, j429) = read_http_json(resp_429).await;
    assert_eq!(s429, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(j429["error"]["code"], "RATE_LIMITED");
    assert_eq!(j429["error"]["retry_after_secs"], 5);

    buyer_srv.abort();
    seller_srv.abort();
}

#[tokio::test]
async fn demo_pay_concurrent_single_flight_rebalance_lock_serialization_and_failure_retry() {
    let tmp = TempDirGuard::new("story32_locks");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
    let rebalance_lock = Arc::new(RwLock::new(()));
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo.clone(),
        vault.clone(),
        false,
    ));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&cfg),
            store.clone(),
            repo.clone(),
            gw.clone(),
            vault.clone(),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock)),
    );
    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        store,
        repo.clone(),
        Arc::clone(&drop_service),
    );

    let now = current_unix_secs();

    // 1. Concurrent single-flight demo-pay gated inside buyer_send_payment:
    //    strictly one 202 Inflight, one 409 ALREADY_INFLIGHT, and send_payment invoked once.
    let (rec_a, k_a) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_a).await.unwrap();
    vault.insert(&rec_a.drop_id, k_a).await;

    let entered_send = Arc::new(Notify::new());
    let proceed_send = Arc::new(Notify::new());
    gw.set_send_payment_gate(Arc::clone(&entered_send), Arc::clone(&proceed_send));

    let req1 = Request::builder()
        .method("POST")
        .uri(format!("/api/drops/{}/demo-pay", rec_a.drop_id))
        .body(Body::empty())
        .unwrap();
    let req2 = Request::builder()
        .method("POST")
        .uri(format!("/api/drops/{}/demo-pay", rec_a.drop_id))
        .body(Body::empty())
        .unwrap();

    let fut1 = tokio::spawn({
        let app = app.clone();
        async move { app.oneshot(req1).await.unwrap() }
    });
    entered_send.notified().await;

    let resp2 = app.clone().oneshot(req2).await.unwrap();
    let (s2, j2) = read_http_json(resp2).await;
    assert_eq!(s2, StatusCode::CONFLICT);
    assert_eq!(j2["error"]["code"], "ALREADY_INFLIGHT");

    proceed_send.notify_one();
    let resp1 = fut1.await.unwrap();
    let (s1, j1) = read_http_json(resp1).await;
    assert_eq!(s1, StatusCode::ACCEPTED);
    assert_eq!(j1, json!({"status": "Inflight"}));
    assert_eq!(gw.send_payment_calls.lock().unwrap().len(), 1);
    gw.clear_send_payment_gate();

    // 2. P1-020 rebalance_lock.write() serialization:
    //    Holding rebalance_lock.write() blocks demo-pay #1 before send_payment while concurrent
    //    demo-pay #2 returns 409 ALREADY_INFLIGHT immediately without deadlock.
    let (rec_b, k_b) = make_drop_record(DropStatus::Pending, 5_000_000, now, now + 3_600);
    repo.insert_drop(&rec_b).await.unwrap();
    vault.insert(&rec_b.drop_id, k_b).await;

    let write_guard = rebalance_lock.write().await;
    let mut fut_b1 = tokio::spawn({
        let app = app.clone();
        let id = rec_b.drop_id.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{id}/demo-pay"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    });

    // Give fut_b1 a brief slice to acquire lifecycle_lock and block on rebalance_lock.read()
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(gw.send_payment_calls.lock().unwrap().len(), 1);

    // Concurrent demo-pay #2 must immediately return 409 ALREADY_INFLIGHT without waiting for write_guard
    let resp_b2 = tokio::time::timeout(
        Duration::from_millis(250),
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_b.drop_id))
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await
    .expect("concurrent demo-pay must not deadlock on rebalance_lock")
    .unwrap();
    let (sb2, jb2) = read_http_json(resp_b2).await;
    assert_eq!(sb2, StatusCode::CONFLICT);
    assert_eq!(jb2["error"]["code"], "ALREADY_INFLIGHT");

    // Verify fut_b1 is indeed still blocked while write_guard is held
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut fut_b1)
            .await
            .is_err(),
        "demo-pay #1 must wait for rebalance_lock.write() release"
    );
    drop(write_guard);

    let resp_b1 = fut_b1.await.unwrap();
    let (sb1, jb1) = read_http_json(resp_b1).await;
    assert_eq!(sb1, StatusCode::ACCEPTED);
    assert_eq!(jb1, json!({"status": "Inflight"}));
    assert_eq!(gw.send_payment_calls.lock().unwrap().len(), 2);

    // 3. send_payment failure (502 FIBER_RPC_ERROR) clears demo_pay_inflight so retry succeeds
    let (rec_c, k_c) = make_drop_record(DropStatus::Pending, 5_000_000, now, now + 3_600);
    repo.insert_drop(&rec_c).await.unwrap();
    vault.insert(&rec_c.drop_id, k_c).await;

    gw.push_send_payment_result(Err(DomainError::UpstreamRpc("transient peer timeout".into())));
    let resp_fail = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_c.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (sf, jf) = read_http_json(resp_fail).await;
    assert_eq!(sf, StatusCode::BAD_GATEWAY);
    assert_eq!(jf["error"]["code"], "FIBER_RPC_ERROR");

    // Retry succeeds after failure cleanup
    let resp_retry = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_c.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (sr, jr) = read_http_json(resp_retry).await;
    assert_eq!(sr, StatusCode::ACCEPTED);
    assert_eq!(jr, json!({"status": "Inflight"}));

    // 4. Async-failed demo-pay retry path via buyer_get_payment == Failed:
    //    Sequential duplicate while get_payment == Inflight returns 409 ALREADY_INFLIGHT,
    //    then once buyer_get_payment reports Failed, retry clears demo_pay_inflight and succeeds.
    gw.set_get_payment_result(
        &rec_c.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );
    let resp_dup_inflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_c.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_di, j_di) = read_http_json(resp_dup_inflight).await;
    assert_eq!(s_di, StatusCode::CONFLICT);
    assert_eq!(j_di["error"]["code"], "ALREADY_INFLIGHT");

    gw.set_get_payment_result(
        &rec_c.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Failed,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );
    let calls_before_async_retry = gw.send_payment_calls.lock().unwrap().len();
    let resp_async_retry = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_c.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_ar, j_ar) = read_http_json(resp_async_retry).await;
    assert_eq!(s_ar, StatusCode::ACCEPTED);
    assert_eq!(j_ar, json!({"status": "Inflight"}));
    assert_eq!(
        gw.send_payment_calls.lock().unwrap().len(),
        calls_before_async_retry + 1
    );

    // 5. Immediate Ok(PaymentResult { status: Failed }) from buyer_send_payment returns 502
    //    FIBER_RPC_ERROR, clears demo_pay_inflight, and allows subsequent retry.
    let (rec_d, k_d) = make_drop_record(DropStatus::Pending, 5_000_000, now, now + 3_600);
    repo.insert_drop(&rec_d).await.unwrap();
    vault.insert(&rec_d.drop_id, k_d).await;

    gw.push_send_payment_result(Ok(PaymentResult {
        status: FiberPaymentStatus::Failed,
        fee_base: None,
        payment_preimage_hex: None,
    }));
    let resp_sync_fail = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_d.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_sf, j_sf) = read_http_json(resp_sync_fail).await;
    assert_eq!(s_sf, StatusCode::BAD_GATEWAY);
    assert_eq!(j_sf["error"]["code"], "FIBER_RPC_ERROR");

    let resp_sync_retry = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_d.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_sr, j_sr) = read_http_json(resp_sync_retry).await;
    assert_eq!(s_sr, StatusCode::ACCEPTED);
    assert_eq!(j_sr, json!({"status": "Inflight"}));

    // 6. Client-side UpstreamRpc timeout after fnn-buyer accepted payment (get_payment == Inflight):
    //    must preserve demo_pay_inflight so retry returns 409 ALREADY_INFLIGHT without duplicate send.
    let (rec_e, k_e) = make_drop_record(DropStatus::Pending, 5_000_000, now, now + 3_600);
    repo.insert_drop(&rec_e).await.unwrap();
    vault.insert(&rec_e.drop_id, k_e).await;
    gw.push_send_payment_result(Err(DomainError::UpstreamRpc("client read timeout".into())));
    gw.set_get_payment_result(
        &rec_e.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );
    let resp_timeout_err = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_e.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_timeout_err.status(), StatusCode::BAD_GATEWAY);

    let calls_before_dup_check = gw.send_payment_calls.lock().unwrap().len();
    let resp_dup_after_timeout = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_e.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_dat, j_dat) = read_http_json(resp_dup_after_timeout).await;
    assert_eq!(s_dat, StatusCode::CONFLICT);
    assert_eq!(j_dat["error"]["code"], "ALREADY_INFLIGHT");
    assert_eq!(
        gw.send_payment_calls.lock().unwrap().len(),
        calls_before_dup_check
    );

    // 7. Cancelling future while awaiting rebalance_lock.read() must NOT wedge demo_pay_inflight.
    let (rec_f, k_f) = make_drop_record(DropStatus::Pending, 5_000_000, now, now + 3_600);
    repo.insert_drop(&rec_f).await.unwrap();
    vault.insert(&rec_f.drop_id, k_f).await;

    let write_guard2 = rebalance_lock.write().await;
    let cancel_handle = tokio::spawn({
        let app = app.clone();
        let id = rec_f.drop_id.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{id}/demo-pay"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    cancel_handle.abort();
    let _ = cancel_handle.await;
    drop(write_guard2);

    let resp_after_cancel = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/drops/{}/demo-pay", rec_f.drop_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (s_ac, j_ac) = read_http_json(resp_after_cancel).await;
    assert_eq!(s_ac, StatusCode::ACCEPTED);
    assert_eq!(j_ac, json!({"status": "Inflight"}));
}

#[tokio::test]
async fn settlement_watcher_happy_path_external_wallet_sse_and_telemetry_counters() {
    let tmp = TempDirGuard::new("story32_watcher_happy");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
    let coordinator = Arc::new(
        DropStateCoordinator::new(repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let drop_service = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&cfg),
        store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
        Arc::clone(&coordinator),
    ));

    let watcher = SettlementWatcher::new(
        Arc::clone(&cfg),
        repo.clone(),
        gw.clone(),
        vault.clone(),
        Arc::clone(&coordinator),
    );
    assert_eq!(watcher.poll_interval(), DEFAULT_SETTLEMENT_POLL_INTERVAL);

    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        store,
        repo.clone(),
        Arc::clone(&drop_service),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{addr}");

    let now = current_unix_secs();
    let (rec_demo, k_demo) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    let k_demo_bytes = *k_demo;
    let k_demo_hex = hex::encode(k_demo_bytes);
    let fee_demo: u64 = rec_demo.fee_base.parse().unwrap();
    repo.insert_drop(&rec_demo).await.unwrap();
    vault.insert(&rec_demo.drop_id, k_demo).await;

    // Subscribe to real SSE BEFORE triggering demo-pay & SettlementWatcher
    let mut sse_resp = client
        .get(format!("{base_url}/api/drops/{}/events", rec_demo.drop_id))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_buf = String::new();
    let init_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(init_frame.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&init_frame.data).unwrap(),
        json!({"status": "Pending", "preimage_hex": null})
    );

    // 1. Trigger demo-pay -> 202 Inflight
    let pay_resp = client
        .post(format!("{base_url}/api/drops/{}/demo-pay", rec_demo.drop_id))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(pay_resp.status(), StatusCode::ACCEPTED);

    // Seller fnn reports Received with ample tlc_expiry_unix
    gw.set_invoice_sequence(
        &rec_demo.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = watcher
        .clone()
        .with_poll_interval(Duration::from_millis(25))
        .spawn(shutdown_rx);

    let held_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .expect("SSE Held frame must arrive");
    assert_eq!(held_frame.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&held_frame.data).unwrap(),
        json!({"status": "Held", "preimage_hex": null})
    );

    let settled_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .expect("SSE Settled frame must arrive");
    assert_eq!(settled_frame.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&settled_frame.data).unwrap(),
        json!({"status": "Settled", "preimage_hex": k_demo_hex})
    );

    let persisted_demo = repo.get_drop(&rec_demo.drop_id).await.unwrap().unwrap();
    assert_eq!(persisted_demo.status, DropStatus::Settled);
    assert_eq!(
        persisted_demo.settled_preimage_hex.as_deref(),
        Some(k_demo_hex.as_str())
    );
    assert!(vault.get(&rec_demo.drop_id).await.is_none());

    // 2. External Fiber wallet payment (without calling demo-pay): Seller fnn directly reports Received
    let (rec_ext, k_ext) = make_drop_record(DropStatus::Pending, 20_000_000, now, now + 3_600);
    let k_ext_bytes = *k_ext;
    let k_ext_hex = hex::encode(k_ext_bytes);
    let fee_ext: u64 = rec_ext.fee_base.parse().unwrap();
    gw.set_invoice_sequence(
        &rec_ext.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    vault.insert(&rec_ext.drop_id, k_ext).await;
    repo.insert_drop(&rec_ext).await.unwrap();

    let mut ext_settled = false;
    for _ in 0..40 {
        if let Some(rec) = repo.get_drop(&rec_ext.drop_id).await.unwrap()
            && rec.status == DropStatus::Settled
        {
            assert_eq!(rec.settled_preimage_hex.as_deref(), Some(k_ext_hex.as_str()));
            ext_settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ext_settled, "external wallet Received invoice must settle automatically");
    assert!(vault.is_empty().await);

    let _ = shutdown_tx.send(true);
    watcher_handle.await.unwrap();
    server_handle.abort();

    let settle_calls = gw.settle_calls.lock().unwrap().clone();
    assert_eq!(settle_calls.len(), 2);
    assert!(settle_calls.contains(&(rec_demo.payment_hash.clone(), k_demo_bytes)));
    assert!(settle_calls.contains(&(rec_ext.payment_hash.clone(), k_ext_bytes)));

    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.settled_drops_count, 2);
    assert_eq!(counters.auto_refunds_count, 0);
    assert_eq!(
        counters.cumulative_lsp_fees_base,
        (fee_demo + fee_ext).to_string()
    );
}

#[tokio::test]
async fn settlement_watcher_inflight_guard_prevents_duplicate_settle_and_head_of_line_blocking() {
    let tmp = TempDirGuard::new("story32_inflight_guard");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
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
    )
    .with_poll_interval(Duration::from_millis(15));

    let now = current_unix_secs();
    let (rec_slow, k_slow) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    let (rec_fast, k_fast) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);

    gw.set_invoice_sequence(
        &rec_slow.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    gw.set_invoice_sequence(
        &rec_fast.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );

    repo.insert_drop(&rec_slow).await.unwrap();
    vault.insert(&rec_slow.drop_id, k_slow).await;
    repo.insert_drop(&rec_fast).await.unwrap();
    vault.insert(&rec_fast.drop_id, k_fast).await;

    let entered = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    gw.set_settle_gate(Arc::clone(&entered), Arc::clone(&proceed));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = watcher.clone().spawn(shutdown_rx);

    // Wait until rec_slow enters seller_settle_invoice and blocks on the Notify barrier.
    entered.notified().await;

    // Wait 80ms (~5 overlapping 15ms ticks) while rec_slow is still blocked inside seller_settle_invoice.
    // InFlightGuard must prevent overlapping ticks from calling seller_settle_invoice again for rec_slow.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(gw.settle_calls.lock().unwrap().len(), 0);

    // Clear the settle gate for new calls, then insert rec_fast_live (Received) while rec_slow's
    // background task is STILL paused on `proceed`. rec_fast_live must settle immediately without
    // head-of-line blocking from rec_slow.
    gw.clear_settle_gate();
    let (rec_fast_live, k_fl) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    gw.set_invoice_sequence(
        &rec_fast_live.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    repo.insert_drop(&rec_fast_live).await.unwrap();
    vault.insert(&rec_fast_live.drop_id, k_fl).await;

    let mut fast_live_settled = false;
    for _ in 0..40 {
        if let Some(rec) = repo.get_drop(&rec_fast_live.drop_id).await.unwrap()
            && rec.status == DropStatus::Settled
        {
            fast_live_settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        fast_live_settled,
        "rec_fast_live must settle while rec_slow was blocked on settle gate"
    );
    assert_eq!(gw.settle_calls.lock().unwrap().len(), 1);

    // Now unblock rec_slow settle, and verify rec_slow is settled strictly ONCE across all overlapping ticks.
    proceed.notify_waiters();

    let mut settled_slow = false;
    for _ in 0..40 {
        if let Some(rec) = repo.get_drop(&rec_slow.drop_id).await.unwrap()
            && rec.status == DropStatus::Settled
        {
            settled_slow = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(settled_slow);
    assert_eq!(gw.settle_calls.lock().unwrap().len(), 2);

    // Verify routine Open poll on SettlementWatcher does NOT hold lifecycle_lock across seller_get_invoice
    // (no spurious 409 ALREADY_INFLIGHT on demo-pay during slow get_invoice RPC).
    let (rec_poll_race, k_pr) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_poll_race).await.unwrap();
    vault.insert(&rec_poll_race.drop_id, k_pr).await;
    let entered_get = Arc::new(Notify::new());
    let proceed_get = Arc::new(Notify::new());
    gw.set_get_invoice_gate(Arc::clone(&entered_get), Arc::clone(&proceed_get));
    gw.set_invoice_sequence(
        &rec_poll_race.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    let poll_task = tokio::spawn({
        let w = watcher.clone();
        async move { w.tick_once(now).await }
    });
    entered_get.notified().await;
    let store_race = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    let drop_svc_race = DropService::new_with_coordinator(
        Arc::clone(&cfg),
        store_race,
        repo.clone(),
        gw.clone(),
        vault.clone(),
        Arc::clone(&coordinator),
    );
    drop_svc_race
        .demo_pay_at(rec_poll_race.drop_id.as_str(), now)
        .await
        .expect("demo-pay must NOT get spurious 409 ALREADY_INFLIGHT during routine Open poll");
    gw.clear_get_invoice_gate();
    proceed_get.notify_waiters();
    poll_task.await.unwrap().unwrap();
    // Mark rec_poll_race Cancelled to keep active set clean for subsequent assertions
    coordinator
        .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
            drop_id: rec_poll_race.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
            updated_at: now + 1,
        })
        .await
        .unwrap();

    // Now test head-of-line isolation via concurrent tick_once while rec_fast is held under lifecycle_lock
    // and another drop (rec_third) is Received.
    let (rec_third, k_third) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    gw.set_invoice_sequence(
        &rec_fast.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    gw.set_invoice_sequence(
        &rec_third.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    repo.insert_drop(&rec_third).await.unwrap();
    vault.insert(&rec_third.drop_id, k_third).await;

    let _hold_fast_lock = coordinator.acquire_lifecycle_lock(&rec_fast.drop_id).await;
    let mut settled_third = false;
    for _ in 0..40 {
        if let Some(rec) = repo.get_drop(&rec_third.drop_id).await.unwrap()
            && rec.status == DropStatus::Settled
        {
            settled_third = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        settled_third,
        "contended lifecycle_lock on one drop must not head-of-line block other drops"
    );
    drop(_hold_fast_lock);

    let _ = shutdown_tx.send(true);
    watcher_handle.await.unwrap();
}

#[tokio::test]
async fn settlement_watcher_withhold_settle_safety_cutoff_missing_k_and_recovery_branches() {
    let tmp = TempDirGuard::new("story32_branches");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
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

    // 1. withhold_settle = true bypass: Pending -> Held, skips settle_invoice & cancel_invoice
    let (rec_wh, k_wh) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_wh).await.unwrap();
    vault.insert(&rec_wh.drop_id, k_wh).await;
    vault.set_withhold_settle(&rec_wh.drop_id, true).await;
    gw.set_invoice_sequence(
        &rec_wh.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );

    let mut sse_rx = coordinator.subscribe(&rec_wh.drop_id).await;
    watcher.tick_once(now).await.unwrap();

    let after_wh = repo.get_drop(&rec_wh.drop_id).await.unwrap().unwrap();
    assert_eq!(after_wh.status, DropStatus::Held);
    assert!(gw.settle_calls.lock().unwrap().is_empty());
    assert!(gw.cancel_calls.lock().unwrap().is_empty());
    assert!(vault.get(&rec_wh.drop_id).await.is_some());
    assert_eq!(sse_rx.try_recv().unwrap().status, DropStatus::Held);
    assert!(sse_rx.try_recv().is_err());

    // Mark rec_wh Cancelled manually so subsequent isolated checks keep a clean active set
    coordinator
        .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
            drop_id: rec_wh.drop_id.clone(),
            expected_from: vec![DropStatus::Held],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
            updated_at: now + 1,
        })
        .await
        .unwrap();

    // 2. Safety cutoff boundary: tlc_expiry_unix tighter than expiry_unix & exact == boundary
    //    now + 300 == tlc_expiry_unix -> unsafe -> cancel_invoice -> Cancelled + AutoRefund + purge K
    let (rec_cut, k_cut) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_cut).await.unwrap();
    vault.insert(&rec_cut.drop_id, k_cut).await;
    gw.set_invoice_sequence(
        &rec_cut.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 300),
        })],
    );
    watcher.tick_once(now).await.unwrap();

    let after_cut = repo.get_drop(&rec_cut.drop_id).await.unwrap().unwrap();
    assert_eq!(after_cut.status, DropStatus::Cancelled);
    assert!(gw.settle_calls.lock().unwrap().is_empty());
    assert_eq!(
        gw.cancel_calls.lock().unwrap().as_slice(),
        std::slice::from_ref(&rec_cut.payment_hash)
    );
    assert!(vault.get(&rec_cut.drop_id).await.is_none());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 1);

    // 3. Missing K in PreimageVault on Received -> transient cancel_invoice failure leaves Held,
    //    then next tick succeeds -> Cancelled + AutoRefund
    let (rec_nok, _) = make_drop_record(DropStatus::Held, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_nok).await.unwrap();
    gw.set_invoice_sequence(
        &rec_nok.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    gw.push_cancel_result(Err(DomainError::UpstreamRpc("transient cancel error".into())));
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_nok.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 1);

    watcher.tick_once(now + 1).await.unwrap();
    let after_nok = repo.get_drop(&rec_nok.drop_id).await.unwrap().unwrap();
    assert_eq!(after_nok.status, DropStatus::Cancelled);
    assert!(gw.settle_calls.lock().unwrap().is_empty());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 2);

    // 4. Paid recovery branch:
    //    4a: K present in PreimageVault
    let (rec_paid_vault, k_pv) = make_drop_record(DropStatus::Held, 10_000_000, now, now + 3_600);
    let k_pv_hex = hex::encode(*k_pv);
    let fee_pv: u64 = rec_paid_vault.fee_base.parse().unwrap();
    repo.insert_drop(&rec_paid_vault).await.unwrap();
    vault.insert(&rec_paid_vault.drop_id, k_pv).await;
    gw.set_invoice_sequence(
        &rec_paid_vault.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    let after_pv = repo.get_drop(&rec_paid_vault.drop_id).await.unwrap().unwrap();
    assert_eq!(after_pv.status, DropStatus::Settled);
    assert_eq!(after_pv.settled_preimage_hex.as_deref(), Some(k_pv_hex.as_str()));
    assert!(vault.get(&rec_paid_vault.drop_id).await.is_none());

    //    4b: PreimageVault empty -> fallback to buyer_get_payment (with 0x prefix normalized)
    let (rec_paid_rpc, k_rpc) = make_drop_record(DropStatus::Pending, 15_000_000, now, now + 3_600);
    let k_rpc_hex = hex::encode(*k_rpc);
    let fee_rpc: u64 = rec_paid_rpc.fee_base.parse().unwrap();
    repo.insert_drop(&rec_paid_rpc).await.unwrap();
    gw.set_invoice_sequence(
        &rec_paid_rpc.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_get_payment_result(
        &rec_paid_rpc.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Success,
            fee_base: Some(1_000),
            payment_preimage_hex: Some(format!("0x{}", k_rpc_hex.to_ascii_uppercase())),
        }),
    );
    watcher.tick_once(now).await.unwrap();
    let after_rpc = repo.get_drop(&rec_paid_rpc.drop_id).await.unwrap().unwrap();
    assert_eq!(after_rpc.status, DropStatus::Settled);
    assert_eq!(after_rpc.settled_preimage_hex.as_deref(), Some(k_rpc_hex.as_str()));

    let counters_paid = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters_paid.settled_drops_count, 2);
    assert_eq!(
        counters_paid.cumulative_lsp_fees_base,
        (fee_pv + fee_rpc).to_string()
    );

    // Idempotency check: second tick causes zero double-counting or extra RPCs
    let get_payment_calls_before = gw.get_payment_calls.load(Ordering::SeqCst);
    watcher.tick_once(now + 1).await.unwrap();
    assert_eq!(
        gw.get_payment_calls.load(Ordering::SeqCst),
        get_payment_calls_before
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap(), counters_paid);

    // 5. Open past expiry_unix (Pending -> Expired, no AutoRefund) & Held Expired (-> AutoRefund)
    let (rec_open_exp, k_oe) = make_drop_record(DropStatus::Pending, 10_000_000, now - 4_000, now - 1);
    repo.insert_drop(&rec_open_exp).await.unwrap();
    vault.insert(&rec_open_exp.drop_id, k_oe).await;
    gw.set_invoice_sequence(
        &rec_open_exp.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_open_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert!(vault.get(&rec_open_exp.drop_id).await.is_none());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 2);

    let (rec_held_exp, _) = make_drop_record(DropStatus::Held, 10_000_000, now - 4_000, now - 1);
    repo.insert_drop(&rec_held_exp).await.unwrap();
    gw.set_invoice_sequence(
        &rec_held_exp.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Expired,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_held_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 3);

    // 6. Transient seller_settle_invoice failure leaves SQLite Held without double-counting,
    //    then next tick succeeds cleanly.
    let (rec_transient, k_tr) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_transient).await.unwrap();
    vault.insert(&rec_transient.drop_id, k_tr).await;
    gw.set_invoice_sequence(
        &rec_transient.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    gw.push_settle_result(Err(DomainError::UpstreamRpc("transient settle timeout".into())));
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_transient.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    assert!(vault.get(&rec_transient.drop_id).await.is_some());

    watcher.tick_once(now + 1).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_transient.drop_id).await.unwrap().unwrap().status,
        DropStatus::Settled
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().settled_drops_count, 3);

    // 7. Seller-cancelled Pending drop purges K without incrementing auto_refunds_count,
    //    Held + Cancelled increments auto_refunds_count (+1), and Expired preserves K only
    //    when ENABLE_HOLD_INVOICE_REISSUE=true.
    let reissue_cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        true,
    );
    let reissue_coord = Arc::new(DropStateCoordinator::new(
        repo.clone(),
        vault.clone(),
        true,
    ));
    let reissue_watcher = SettlementWatcher::new(
        reissue_cfg,
        repo.clone(),
        gw.clone(),
        vault.clone(),
        reissue_coord,
    );
    let (rec_reissue_exp, k_re) = make_drop_record(DropStatus::Pending, 10_000_000, now, now - 1);
    repo.insert_drop(&rec_reissue_exp).await.unwrap();
    vault.insert(&rec_reissue_exp.drop_id, k_re).await;
    gw.set_invoice_sequence(
        &rec_reissue_exp.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Expired,
            tlc_expiry_unix: None,
        })],
    );

    let (rec_seller_cancel, k_sc) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_seller_cancel).await.unwrap();
    vault.insert(&rec_seller_cancel.drop_id, k_sc).await;
    gw.set_invoice_sequence(
        &rec_seller_cancel.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Cancelled,
            tlc_expiry_unix: None,
        })],
    );

    let (rec_held_cancel, k_hc) = make_drop_record(DropStatus::Held, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_held_cancel).await.unwrap();
    vault.insert(&rec_held_cancel.drop_id, k_hc).await;
    gw.set_invoice_sequence(
        &rec_held_cancel.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Cancelled,
            tlc_expiry_unix: None,
        })],
    );

    reissue_watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_reissue_exp.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert!(
        vault.get(&rec_reissue_exp.drop_id).await.is_some(),
        "Expired drop must retain K in PreimageVault when ENABLE_HOLD_INVOICE_REISSUE=true"
    );
    assert_eq!(
        repo.get_drop(&rec_seller_cancel.drop_id).await.unwrap().unwrap().status,
        DropStatus::Cancelled
    );
    assert!(
        vault.get(&rec_seller_cancel.drop_id).await.is_none(),
        "Cancelled drop must purge K even when ENABLE_HOLD_INVOICE_REISSUE=true"
    );
    assert_eq!(
        repo.get_drop(&rec_held_cancel.drop_id).await.unwrap().unwrap().status,
        DropStatus::Cancelled
    );
    assert!(vault.get(&rec_held_cancel.drop_id).await.is_none());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 4);

    // 8. Partial-failure isolation on seller_get_invoice error alongside a healthy Received drop:
    //    tick_once returns Ok(()), skips failing drop, and settles healthy drop.
    let (rec_rpc_err, k_re_err) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    let (rec_healthy, k_hl) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_rpc_err).await.unwrap();
    vault.insert(&rec_rpc_err.drop_id, k_re_err).await;
    repo.insert_drop(&rec_healthy).await.unwrap();
    vault.insert(&rec_healthy.drop_id, k_hl).await;
    gw.set_invoice_sequence(
        &rec_rpc_err.payment_hash,
        vec![Err(DomainError::UpstreamRpc("get_invoice peer timeout".into()))],
    );
    gw.set_invoice_sequence(
        &rec_healthy.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_rpc_err.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    assert_eq!(
        repo.get_drop(&rec_healthy.drop_id).await.unwrap().unwrap().status,
        DropStatus::Settled
    );
    coordinator
        .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
            drop_id: rec_rpc_err.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
            updated_at: now + 1,
        })
        .await
        .unwrap();

    // 9. Received past expiry_unix (now >= fresh.expiry_unix, even with tlc_expiry_unix = None)
    //    cancels invoice and transitions to DropStatus::Expired + AutoRefund.
    let (rec_rx_exp, k_rxe) = make_drop_record(DropStatus::Pending, 10_000_000, now, now);
    repo.insert_drop(&rec_rx_exp).await.unwrap();
    vault.insert(&rec_rx_exp.drop_id, k_rxe).await;
    gw.set_invoice_sequence(
        &rec_rx_exp.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    let after_rx_exp = repo.get_drop(&rec_rx_exp.drop_id).await.unwrap().unwrap();
    assert_eq!(after_rx_exp.status, DropStatus::Expired);
    assert!(vault.get(&rec_rx_exp.drop_id).await.is_none());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 5);

    // 10. Open past expiry_unix with transient seller_cancel_invoice error retries next tick
    //     rather than marking SQLite Expired while Fiber invoice remains Open.
    let (rec_open_retry, k_or) = make_drop_record(DropStatus::Pending, 10_000_000, now - 10, now - 1);
    repo.insert_drop(&rec_open_retry).await.unwrap();
    vault.insert(&rec_open_retry.drop_id, k_or).await;
    gw.set_invoice_sequence(
        &rec_open_retry.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Open,
            tlc_expiry_unix: None,
        })],
    );
    gw.push_cancel_result(Err(DomainError::UpstreamRpc("transient cancel failure".into())));
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_open_retry.drop_id).await.unwrap().unwrap().status,
        DropStatus::Pending
    );
    watcher.tick_once(now + 1).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_open_retry.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );

    // 11. TTL-expired drop (now >= created_at + BLOB_TTL_SECS) receiving a payment must NOT settle:
    //     cancels invoice and marks Expired + AutoRefund.
    let (rec_ttl_rx, k_trx) = make_drop_record(DropStatus::Pending, 10_000_000, now - 4_000, now + 3_600);
    repo.insert_drop(&rec_ttl_rx).await.unwrap();
    vault.insert(&rec_ttl_rx.drop_id, k_trx).await;
    gw.set_invoice_sequence(
        &rec_ttl_rx.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_ttl_rx.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 6);
}

#[tokio::test]
async fn settlement_watcher_enforces_3s_sla_timeout_on_settle_and_cancel() {
    let tmp = TempDirGuard::new("story32_sla_timeout");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
    let coordinator = Arc::new(DropStateCoordinator::new(repo.clone(), vault.clone(), false));
    let watcher = SettlementWatcher::new(cfg, repo.clone(), gw.clone(), vault.clone(), coordinator);

    let now = 1_800_000_000i64;

    // 1. seller_settle_invoice hangs past 3s SETTLE_SLA_DURATION -> leaves drop Held, next tick settles
    let (rec_settle_to, k_sto) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_settle_to).await.unwrap();
    vault.insert(&rec_settle_to.drop_id, k_sto).await;
    gw.set_invoice_sequence(
        &rec_settle_to.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    let entered_settle = Arc::new(Notify::new());
    let never_proceed_settle = Arc::new(Notify::new());
    gw.set_settle_gate(Arc::clone(&entered_settle), Arc::clone(&never_proceed_settle));

    tokio::time::pause();
    let tick_fut = tokio::spawn({
        let w = watcher.clone();
        async move { w.tick_once(now).await }
    });
    entered_settle.notified().await;
    tokio::time::advance(Duration::from_secs(4)).await;
    tick_fut.await.unwrap().unwrap();
    tokio::time::resume();

    assert_eq!(
        repo.get_drop(&rec_settle_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    assert!(vault.get(&rec_settle_to.drop_id).await.is_some());
    assert_eq!(repo.get_telemetry_counters().await.unwrap().settled_drops_count, 0);

    gw.clear_settle_gate();
    watcher.tick_once(now + 4).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_settle_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Settled
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().settled_drops_count, 1);

    // 2. seller_cancel_invoice hangs past 3s SETTLE_SLA_DURATION -> leaves drop Held, next tick cancels
    let (rec_cancel_to, k_cto) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_cancel_to).await.unwrap();
    vault.insert(&rec_cancel_to.drop_id, k_cto).await;
    gw.set_invoice_sequence(
        &rec_cancel_to.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 100),
        })],
    );
    let entered_cancel = Arc::new(Notify::new());
    let never_proceed_cancel = Arc::new(Notify::new());
    gw.set_cancel_gate(Arc::clone(&entered_cancel), Arc::clone(&never_proceed_cancel));

    tokio::time::pause();
    let tick_fut2 = tokio::spawn({
        let w = watcher.clone();
        async move { w.tick_once(now).await }
    });
    entered_cancel.notified().await;
    tokio::time::advance(Duration::from_secs(4)).await;
    tick_fut2.await.unwrap().unwrap();
    tokio::time::resume();

    assert_eq!(
        repo.get_drop(&rec_cancel_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 0);

    gw.clear_cancel_gate();
    watcher.tick_once(now + 4).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_cancel_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Cancelled
    );
    assert_eq!(repo.get_telemetry_counters().await.unwrap().auto_refunds_count, 1);
}

#[derive(Clone)]
struct SharedLogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedLogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedLogBuffer {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn settlement_watcher_logs_never_leak_preimage_k_or_hex() {
    let tmp = TempDirGuard::new("story32_log_scrub");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
    let coordinator = Arc::new(DropStateCoordinator::new(repo.clone(), vault.clone(), false));
    let watcher = SettlementWatcher::new(cfg, repo.clone(), gw.clone(), vault.clone(), coordinator);

    let now = 1_800_000_000i64;
    let (rec, k) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    let k_hex = hex::encode(*k);
    repo.insert_drop(&rec).await.unwrap();
    vault.insert(&rec.drop_id, k).await;

    gw.set_invoice_sequence(
        &rec.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 3_500),
        })],
    );
    gw.push_settle_result(Err(DomainError::UpstreamRpc(format!(
        "simulated leak check preimage_k={k_hex}"
    ))));

    let log_buf = SharedLogBuffer(Arc::new(Mutex::new(Vec::new())));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer({
            let b = log_buf.clone();
            move || ScrubbingWriter::new(b.clone())
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    watcher.tick_once(now).await.unwrap();
    watcher.tick_once(now + 1).await.unwrap();

    let logs = String::from_utf8_lossy(&log_buf.0.lock().unwrap()).to_string();
    assert!(!logs.trim().is_empty());
    assert!(!logs.contains(&k_hex), "preimage_hex leaked in logs: {logs}");
}

#[tokio::test]
async fn live_binary_end_to_end_create_demo_pay_watcher_settle_and_sse() {
    let tmp = TempDirGuard::new("story32_live_bin");
    let (mock_fnn_state, buyer_url, seller_url, buyer_srv, seller_srv) =
        spawn_mock_fnn_servers(true).await;

    let signing = test_signing_key();
    let pubkey_hex = hex::encode(signing.verifying_key().to_bytes());
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");
    let db_path = tmp.path().join("bin.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = tmp.path().join("blobs");

    let stdout_log_path = tmp.path().join("bin_stdout.log");
    let stderr_log_path = tmp.path().join("bin_stderr.log");
    let stdout_file = std::fs::File::create(&stdout_log_path).unwrap();
    let stderr_file = std::fs::File::create(&stderr_log_path).unwrap();

    let bin_path = env!("CARGO_BIN_EXE_kagidrop-api");
    let child = Command::new(bin_path)
        .env("KAGIDROP_ENV", "test")
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", &pubkey_hex)
        .env("STORAGE_BACKEND", "local")
        .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
        .env("DATABASE_URL", &db_url)
        .env("BIND_ADDR", &bind_addr)
        .env("FNN_BUYER_RPC_URL", &buyer_url)
        .env("FNN_LSP_RPC_URL", &seller_url)
        .env("FNN_SELLER_RPC_URL", &seller_url)
        .env("RATE_LIMIT_DEMO_PAY_PER_MIN", "120")
        .env("RATE_LIMIT_DEMO_PAY_BURST", "30")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("failed to spawn kagidrop-api binary");
    let _guard = ChildKillGuard::new(child);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{bind_addr}");

    let mut ready = false;
    for _ in 0..40 {
        if let Ok(resp) = client.get(format!("{base_url}/api/config")).send().await
            && resp.status() == StatusCode::OK
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "kagidrop-api binary failed to listen on {bind_addr}");

    // 1. POST /api/drops with PNG deliverable
    let png = make_sample_png_bytes();
    let boundary = "----KagiDropStory32Boundary";
    let mut multipart_body = Vec::new();
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n10000000\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"art.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(&png);
    multipart_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let created_resp = client
        .post(format!("{base_url}/api/drops"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(multipart_body)
        .send()
        .await
        .unwrap();
    assert_eq!(created_resp.status(), StatusCode::CREATED);
    let created_json: Value = created_resp.json().await.unwrap();
    let drop_id = created_json["drop_id"].as_str().unwrap().to_string();
    let seller_token = created_json["seller_token"].as_str().unwrap().to_string();
    let salt_b64url = created_json["salt_b64url"].as_str().unwrap().to_string();

    // 2. Connect to GET /api/drops/{id}/events SSE before demo-pay
    let mut sse_resp = client
        .get(format!("{base_url}/api/drops/{drop_id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_buf = String::new();
    let init_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(init_frame.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&init_frame.data).unwrap(),
        json!({"status": "Pending", "preimage_hex": null})
    );

    // 3. POST /api/drops/{id}/demo-pay -> 202 Inflight; mock buyer auto-flips invoice to Received
    let pay_resp = client
        .post(format!("{base_url}/api/drops/{drop_id}/demo-pay"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(pay_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(
        pay_resp.json::<Value>().await.unwrap(),
        json!({"status": "Inflight"})
    );

    // 4. Live 500ms SettlementWatcher inside the binary transitions Pending -> Held -> Settled
    let held_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
        .await
        .expect("Held SSE frame must arrive within 3s");
    assert_eq!(
        serde_json::from_str::<Value>(&held_frame.data).unwrap(),
        json!({"status": "Held", "preimage_hex": null})
    );

    let settled_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
        .await
        .expect("Settled SSE frame must arrive within 3s");
    let settled_val: Value = serde_json::from_str(&settled_frame.data).unwrap();
    assert_eq!(settled_val["status"], "Settled");
    let preimage_hex = settled_val["preimage_hex"].as_str().unwrap();
    assert_eq!(preimage_hex.len(), 64);

    // 5. Verify mock seller settle_invoice received 0x + preimage_hex
    let settle_calls = mock_fnn_state.captured_settle.lock().unwrap().clone();
    assert_eq!(settle_calls.len(), 1);
    assert_eq!(
        settle_calls[0]["payment_preimage"],
        format!("0x{preimage_hex}")
    );

    // 6. Verify GET /api/drops/{id} reports Settled + preimage_hex
    let meta_resp = client
        .get(format!("{base_url}/api/drops/{drop_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(meta_resp.status(), StatusCode::OK);
    let meta_json: Value = meta_resp.json().await.unwrap();
    assert_eq!(meta_json["status"], "Settled");
    assert_eq!(meta_json["settled_preimage_hex"], preimage_hex);
    let expected_fee_base = meta_json["fee_base"].as_str().unwrap().to_string();

    drop(sse_resp);
    drop(_guard);
    buyer_srv.abort();
    seller_srv.abort();

    // 7. Verify live binary logs never leaked secrets and SQLite telemetry_counters updated accurately
    let stdout_logs = std::fs::read_to_string(&stdout_log_path).unwrap();
    let stderr_logs = std::fs::read_to_string(&stderr_log_path).unwrap();
    let combined_logs = format!("{stdout_logs}\n{stderr_logs}");
    assert!(!combined_logs.contains(preimage_hex), "preimage_hex leaked in binary logs");
    assert!(!combined_logs.contains(&seller_token), "seller_token leaked in binary logs");
    assert!(!combined_logs.contains(&salt_b64url), "salt_b64url leaked in binary logs");

    let verify_repo = SqliteDropRepository::connect(&db_url).await.unwrap();
    let counters = verify_repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.settled_drops_count, 1);
    assert_eq!(counters.auto_refunds_count, 0);
    assert_eq!(counters.cumulative_lsp_fees_base, expected_fee_base);
}

#[tokio::test]
async fn demo_pay_client_abort_64_entry_prune_and_post_rebalance_safety_recheck() {
    let tmp = TempDirGuard::new("story32_demo_harden");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
    let rebalance_lock = Arc::new(RwLock::new(()));
    let coordinator = Arc::new(DropStateCoordinator::new(
        repo.clone(),
        vault.clone(),
        false,
    ));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&cfg),
            store,
            repo.clone(),
            gw.clone(),
            vault.clone(),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock)),
    );

    let now = 1_850_000_000i64;

    // 1. Aborting caller mid-buyer_send_payment: non-cancellable spawned task retains locks until
    //    RPC finishes, releases locks cleanly afterwards, and preserves inflight state.
    let (rec_abort, k_ab) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_abort).await.unwrap();
    vault.insert(&rec_abort.drop_id, k_ab).await;
    gw.set_get_payment_result(
        &rec_abort.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Inflight,
            fee_base: None,
            payment_preimage_hex: None,
        }),
    );
    let entered_send = Arc::new(Notify::new());
    let proceed_send = Arc::new(Notify::new());
    gw.set_send_payment_gate(Arc::clone(&entered_send), Arc::clone(&proceed_send));

    let abort_task = tokio::spawn({
        let ds = Arc::clone(&drop_service);
        let id = rec_abort.drop_id.as_str().to_string();
        async move { ds.demo_pay_at(&id, now).await }
    });
    entered_send.notified().await;
    abort_task.abort();
    let _ = abort_task.await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    // While background send_payment is still running, lifecycle_lock remains held by the task.
    assert!(
        coordinator
            .try_acquire_lifecycle_lock(&rec_abort.drop_id)
            .await
            .is_err(),
        "lifecycle_lock must remain held until non-cancellable buyer_send_payment finishes"
    );

    proceed_send.notify_one();
    tokio::time::sleep(Duration::from_millis(20)).await;
    gw.clear_send_payment_gate();
    assert!(
        coordinator
            .try_acquire_lifecycle_lock(&rec_abort.drop_id)
            .await
            .is_ok(),
        "lifecycle_lock must release once non-cancellable buyer_send_payment finishes"
    );
    let dup_after_abort = drop_service
        .demo_pay_at(rec_abort.drop_id.as_str(), now + 1)
        .await;
    assert!(
        matches!(dup_after_abort, Err(DomainError::AlreadyInflight(_))),
        "inflight state must persist after client abort when send_payment succeeded: {dup_after_abort:?}"
    );

    // 2. 64-entry demo_pay_inflight pruning clears stale expired entries without blocking.
    for i in 0..66 {
        let (r, _) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 350);
        repo.insert_drop(&r).await.unwrap();
        drop_service
            .demo_pay_at(r.drop_id.as_str(), now + i / 100)
            .await
            .unwrap();
    }
    let (rec_post_prune, _) = make_drop_record(DropStatus::Pending, 10_000_000, now + 500, now + 1_000);
    repo.insert_drop(&rec_post_prune).await.unwrap();
    drop_service
        .demo_pay_at(rec_post_prune.drop_id.as_str(), now + 500)
        .await
        .unwrap();

    // 3. Post-rebalance_lock expiry/safety-margin re-check rejects payment when waiting on
    //    rebalance_lock.write() pushed the drop into the settle_safety_margin_secs (300s) cutoff.
    let calls_before_recheck = gw.send_payment_calls.lock().unwrap().len();
    let (rec_margin, _) = make_drop_record(DropStatus::Pending, 10_000_000, now, now + 301);
    repo.insert_drop(&rec_margin).await.unwrap();

    let write_guard = rebalance_lock.write().await;
    let margin_fut = tokio::spawn({
        let ds = Arc::clone(&drop_service);
        let id = rec_margin.drop_id.as_str().to_string();
        async move { ds.demo_pay_at(&id, now).await }
    });
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    drop(write_guard);

    let margin_res = margin_fut.await.unwrap();
    assert!(
        matches!(margin_res, Err(DomainError::Conflict(_))),
        "expected Conflict when rebalance wait crosses safety margin, got: {margin_res:?}"
    );
    assert_eq!(
        gw.send_payment_calls.lock().unwrap().len(),
        calls_before_recheck,
        "must not invoke buyer_send_payment after post-rebalance safety re-check fails"
    );
}

#[tokio::test]
async fn settlement_watcher_and_ttl_sweeper_recovery_timeouts_and_preimage_verify() {
    let tmp = TempDirGuard::new("story32_watcher_ttl_harden");
    let cfg = build_test_config(
        tmp.path(),
        "http://127.0.0.1:18227",
        "http://127.0.0.1:18229",
        120,
        20,
        300,
        false,
    );
    let repo = Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(ScriptedFiberGateway::default());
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
    let now = 1_900_000_000i64;

    // 1. TTL-expired Paid invoice WITH valid K in vault commits Settled cleanly.
    let (rec_ttl_paid_ok, k_tpo) =
        make_drop_record(DropStatus::Held, 10_000_000, now - 4_000, now + 3_600);
    let k_tpo_hex = hex::encode(*k_tpo);
    repo.insert_drop(&rec_ttl_paid_ok).await.unwrap();
    vault.insert(&rec_ttl_paid_ok.drop_id, k_tpo).await;
    gw.set_invoice_sequence(
        &rec_ttl_paid_ok.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    let after_tpo = repo.get_drop(&rec_ttl_paid_ok.drop_id).await.unwrap().unwrap();
    assert_eq!(after_tpo.status, DropStatus::Settled);
    assert_eq!(after_tpo.settled_preimage_hex.as_deref(), Some(k_tpo_hex.as_str()));

    // 2. TTL-expired Paid invoice with NO recoverable preimage logs once and returns Ok(())
    //    (does not error-loop past TTL).
    let (rec_ttl_paid_missing, _) =
        make_drop_record(DropStatus::Held, 10_000_000, now - 4_000, now + 3_600);
    repo.insert_drop(&rec_ttl_paid_missing).await.unwrap();
    gw.set_invoice_sequence(
        &rec_ttl_paid_missing.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    watcher.tick_once(now).await.unwrap();
    assert_eq!(
        repo.get_drop(&rec_ttl_paid_missing.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    // Clean up active row before next isolated sub-checks.
    assert!(
        coordinator
            .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
                drop_id: rec_ttl_paid_missing.drop_id.clone(),
                expected_from: vec![DropStatus::Held],
                new_status: DropStatus::Expired,
                settled_preimage_hex: None,
                counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
                updated_at: now + 1,
            })
            .await
            .unwrap()
    );

    // 3. Recovered preimage whose SHA-256(K) != payment_hash is rejected without settling.
    let (rec_bad_preimage, _) = make_drop_record(DropStatus::Held, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_bad_preimage).await.unwrap();
    gw.set_invoice_sequence(
        &rec_bad_preimage.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_get_payment_result(
        &rec_bad_preimage.payment_hash,
        Ok(PaymentResult {
            status: FiberPaymentStatus::Success,
            fee_base: Some(1_000),
            payment_preimage_hex: Some("aa".repeat(32)),
        }),
    );
    let mismatch_res = watcher.tick_once(now).await;
    assert!(mismatch_res.is_err(), "mismatched SHA-256 preimage recovery must fail");
    assert_eq!(
        repo.get_drop(&rec_bad_preimage.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );
    coordinator
        .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
            drop_id: rec_bad_preimage.drop_id.clone(),
            expected_from: vec![DropStatus::Held],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
            updated_at: now + 1,
        })
        .await
        .unwrap();

    // 4. 3s buyer_get_payment timeout during Paid recovery AND 3s Expired best-effort cancel timeout.
    let (rec_gp_to, _) = make_drop_record(DropStatus::Held, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_gp_to).await.unwrap();
    gw.set_invoice_sequence(
        &rec_gp_to.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    let entered_gp = Arc::new(Notify::new());
    let never_gp = Arc::new(Notify::new());
    gw.set_get_payment_gate(Arc::clone(&entered_gp), Arc::clone(&never_gp));

    tokio::time::pause();
    let gp_tick = tokio::spawn({
        let w = watcher.clone();
        async move { w.tick_once(now).await }
    });
    entered_gp.notified().await;
    tokio::time::advance(Duration::from_secs(4)).await;
    let gp_res = gp_tick.await.unwrap();
    tokio::time::resume();
    assert!(gp_res.is_err(), "hanging buyer_get_payment must time out at 3s SLA");
    gw.clear_get_payment_gate();
    coordinator
        .commit_transition(kagidrop_api::application::state_coordinator::StateTransitionRequest {
            drop_id: rec_gp_to.drop_id.clone(),
            expected_from: vec![DropStatus::Held],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: kagidrop_api::domain::ports::CounterDelta::None,
            updated_at: now + 1,
        })
        .await
        .unwrap();

    let (rec_exp_cancel_to, _) =
        make_drop_record(DropStatus::Pending, 10_000_000, now, now + 3_600);
    repo.insert_drop(&rec_exp_cancel_to).await.unwrap();
    gw.set_invoice_sequence(
        &rec_exp_cancel_to.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Expired,
            tlc_expiry_unix: None,
        })],
    );
    let entered_ec = Arc::new(Notify::new());
    let never_ec = Arc::new(Notify::new());
    gw.set_cancel_gate(Arc::clone(&entered_ec), Arc::clone(&never_ec));

    tokio::time::pause();
    let ec_tick = tokio::spawn({
        let w = watcher.clone();
        async move { w.tick_once(now).await }
    });
    entered_ec.notified().await;
    tokio::time::advance(Duration::from_secs(4)).await;
    ec_tick.await.unwrap().unwrap();
    tokio::time::resume();
    gw.clear_cancel_gate();
    assert_eq!(
        repo.get_drop(&rec_exp_cancel_to.drop_id).await.unwrap().unwrap().status,
        DropStatus::Expired,
        "Expired best-effort cancel timeout must still commit Expired"
    );

    // 5. TtlSweeper + DropStateCoordinator coordination:
    //    - Expiring Paid invoice skips seller_cancel_invoice and recovers Settled before purge
    //    - Expiring Received invoice cancels invoice and commits AutoRefund before purge
    let counters_before_sweep = repo.get_telemetry_counters().await.unwrap();
    let (rec_sw_paid, k_sw_paid) =
        make_drop_record(DropStatus::Held, 10_000_000, now - 4_000, now + 3_600);
    let (rec_sw_recv, k_sw_recv) =
        make_drop_record(DropStatus::Held, 10_000_000, now - 4_000, now + 3_600);
    for (rec, k) in [(&rec_sw_paid, k_sw_paid), (&rec_sw_recv, k_sw_recv)] {
        store.put_preview(&rec.drop_id, b"pv".to_vec(), "image/png").await.unwrap();
        store.put_ciphertext(&rec.drop_id, b"ct".to_vec()).await.unwrap();
        repo.insert_drop(rec).await.unwrap();
        vault.insert(&rec.drop_id, k).await;
    }
    gw.set_invoice_sequence(
        &rec_sw_paid.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Paid,
            tlc_expiry_unix: None,
        })],
    );
    gw.set_invoice_sequence(
        &rec_sw_recv.payment_hash,
        vec![Ok(InvoiceState {
            status: FiberInvoiceStatus::Received,
            tlc_expiry_unix: Some(now + 100),
        })],
    );
    let cancel_calls_before_sweep = gw.cancel_calls.lock().unwrap().len();
    let sweeper = TtlSweeper::new(
        repo.clone(),
        store,
        StorageBackend::Local,
        cfg.blob_ttl_secs,
    )
    .with_vault(vault)
    .with_fiber_gateway(gw.clone())
    .with_state_coordinator(coordinator);

    let report = sweeper.sweep_once(now).await.unwrap();
    assert!(report.purged_drop_ids.contains(&rec_sw_paid.drop_id));
    assert!(report.purged_drop_ids.contains(&rec_sw_recv.drop_id));

    let cancel_calls_after_sweep = gw.cancel_calls.lock().unwrap().clone();
    let new_cancels = &cancel_calls_after_sweep[cancel_calls_before_sweep..];
    assert!(
        !new_cancels.contains(&rec_sw_paid.payment_hash),
        "TtlSweeper must NEVER cancel a Paid invoice"
    );
    assert!(
        new_cancels.contains(&rec_sw_recv.payment_hash),
        "TtlSweeper must cancel an expiring Received Hold Invoice"
    );

    let counters_after_sweep = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(
        counters_after_sweep.settled_drops_count,
        counters_before_sweep.settled_drops_count + 1
    );
    assert_eq!(
        counters_after_sweep.auto_refunds_count,
        counters_before_sweep.auto_refunds_count + 1
    );
}
