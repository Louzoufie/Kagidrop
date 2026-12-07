use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use ed25519_dalek::SigningKey;
use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock};
use tokio::task::JoinHandle;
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
use kagidrop_api::application::drop_service::{CreateDropInput, DropService};
use kagidrop_api::application::state_coordinator::DropStateCoordinator;
use kagidrop_api::domain::attest::{AttestInput, attest_and_encrypt};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus, HoldInvoiceCreated,
    HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult, UdtTypeScript,
};
use kagidrop_api::domain::ports::{DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::domain::pricing::{LSP_FEE_PPM, PPM_DENOMINATOR};
use kagidrop_api::workers::settlement_watcher::SettlementWatcher;

const INITIAL_DIRECTIONAL_UDT_BASE: u64 = 1_000_000_000_000;
static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kagidrop_{prefix}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn test_signing_key() -> SigningKey {
    let mut seed = [0u8; 32];
    hex::decode_to_slice(EXAMPLE_WORKER_PRIVKEY_HEX, &mut seed).expect("valid key hex");
    SigningKey::from_bytes(&seed)
}

fn default_udt_script() -> UdtTypeScript {
    UdtTypeScript {
        code_hash: format!("0x{}", "ab".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x01020304".to_string(),
    }
}

fn expected_fee_base(net_udt_base: u64) -> u64 {
    let fee_u128 =
        (u128::from(net_udt_base) * u128::from(LSP_FEE_PPM)).div_ceil(u128::from(PPM_DENOMINATOR));
    u64::try_from(fee_u128).expect("fee fits u64")
}

fn make_sample_png_bytes() -> Vec<u8> {
    let mut img = RgbaImage::new(16, 16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 16) as u8, (y * 16) as u8, 210, 255]);
    }
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(&img, 16, 16, ExtendedColorType::Rgba8)
        .expect("encode sample png");
    buf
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

async fn read_http_json(resp: axum::response::Response) -> (StatusCode, axum::http::HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1_048_576)
        .await
        .expect("read body");
    let json = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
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

#[derive(Clone)]
struct SharedBufferMakeWriter(Arc<Mutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for SharedBufferMakeWriter {
    type Writer = ScrubbingWriter<SharedVecSink>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(SharedVecSink(Arc::clone(&self.0)))
    }
}

struct SharedVecSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedVecSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// =============================================================================
// Stateful 3-Node Mock Fiber Trio (`Buyer -> KagiDrop_LSP -> Seller`) with `list_channels`
// =============================================================================

#[derive(Clone, Debug)]
struct MockPendingTlc {
    payment_hash: String,
    amount_base: u64,
    expiry_unix: i64,
}

#[derive(Clone, Debug)]
struct MockChannel {
    channel_id: String,
    side_a_local: u64,
    side_b_local: u64,
    pending_tlcs: Vec<MockPendingTlc>,
}

#[derive(Clone, Debug)]
struct MockInvoiceRecord {
    payment_hash: String,
    amount_base: u64,
    status: String,
    tlc_expiry_unix: Option<i64>,
}

#[derive(Clone, Debug)]
struct MockPaymentRecord {
    payment_hash: String,
    status: String,
    fee_base: u64,
    payment_preimage: Option<String>,
}

struct MockFiberTrioState {
    udt_type_script: UdtTypeScript,
    ch_buyer_lsp: MockChannel,
    ch_lsp_seller: MockChannel,
    invoices_by_hash: HashMap<String, MockInvoiceRecord>,
    hash_by_invoice: HashMap<String, String>,
    payments_by_hash: HashMap<String, MockPaymentRecord>,
    captured_settle: Vec<Value>,
    captured_cancel: Vec<Value>,
    tlc_expiry_offset_secs: i64,
}

impl MockFiberTrioState {
    fn new(udt_type_script: UdtTypeScript) -> Self {
        Self {
            udt_type_script,
            ch_buyer_lsp: MockChannel {
                channel_id: format!("0x{}", "11".repeat(32)),
                side_a_local: INITIAL_DIRECTIONAL_UDT_BASE,
                side_b_local: INITIAL_DIRECTIONAL_UDT_BASE,
                pending_tlcs: Vec::new(),
            },
            ch_lsp_seller: MockChannel {
                channel_id: format!("0x{}", "22".repeat(32)),
                side_a_local: INITIAL_DIRECTIONAL_UDT_BASE,
                side_b_local: INITIAL_DIRECTIONAL_UDT_BASE,
                pending_tlcs: Vec::new(),
            },
            invoices_by_hash: HashMap::new(),
            hash_by_invoice: HashMap::new(),
            payments_by_hash: HashMap::new(),
            captured_settle: Vec::new(),
            captured_cancel: Vec::new(),
            tlc_expiry_offset_secs: 3_600,
        }
    }

    fn set_tlc_expiry_offset_secs(&mut self, offset: i64) {
        self.tlc_expiry_offset_secs = offset;
    }

    fn format_channel(&self, channel: &MockChannel, perspective_is_a: bool) -> Value {
        let (local, remote) = if perspective_is_a {
            (channel.side_a_local, channel.side_b_local)
        } else {
            (channel.side_b_local, channel.side_a_local)
        };
        let tlcs: Vec<Value> = channel
            .pending_tlcs
            .iter()
            .map(|t| {
                json!({
                    "payment_hash": format!("0x{}", t.payment_hash),
                    "amount": format!("0x{:x}", t.amount_base),
                    "expiry": format!("0x{:x}", t.expiry_unix.max(0)),
                })
            })
            .collect();
        json!({
            "channel_id": channel.channel_id,
            "state": "ChannelReady",
            "local_balance": format!("0x{:x}", local),
            "remote_balance": format!("0x{:x}", remote),
            "pending_tlcs": tlcs,
            "funding_udt_type_script": {
                "code_hash": self.udt_type_script.code_hash,
                "hash_type": self.udt_type_script.hash_type,
                "args": self.udt_type_script.args,
            }
        })
    }
}

struct MockFiberTrio {
    state: Arc<Mutex<MockFiberTrioState>>,
    buyer_url: String,
    lsp_url: String,
    seller_url: String,
    handles: Vec<JoinHandle<()>>,
}

impl MockFiberTrio {
    async fn spawn(udt_type_script: UdtTypeScript) -> Self {
        let state = Arc::new(Mutex::new(MockFiberTrioState::new(udt_type_script)));
        let (buyer_url, buyer_h) = spawn_node_rpc(Arc::clone(&state), TrioRole::Buyer).await;
        let (lsp_url, lsp_h) = spawn_node_rpc(Arc::clone(&state), TrioRole::Lsp).await;
        let (seller_url, seller_h) = spawn_node_rpc(Arc::clone(&state), TrioRole::Seller).await;
        Self {
            state,
            buyer_url,
            lsp_url,
            seller_url,
            handles: vec![buyer_h, lsp_h, seller_h],
        }
    }

    fn client(&self, udt_type_script: UdtTypeScript) -> FnnRpcClient {
        FnnRpcClient::new(
            self.buyer_url.clone(),
            self.lsp_url.clone(),
            self.seller_url.clone(),
            "Fibt",
            udt_type_script,
        )
        .expect("construct FnnRpcClient")
    }
}

impl Drop for MockFiberTrio {
    fn drop(&mut self) {
        for h in self.handles.drain(..) {
            h.abort();
        }
    }
}

#[derive(Clone, Copy)]
enum TrioRole {
    Buyer,
    Lsp,
    Seller,
}

async fn spawn_node_rpc(
    state: Arc<Mutex<MockFiberTrioState>>,
    role: TrioRole,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock Fiber node");
    let addr = listener.local_addr().expect("local_addr");
    let app = Router::new()
        .route(
            "/",
            post(move |AxumState(s): AxumState<Arc<Mutex<MockFiberTrioState>>>, Json(req): Json<Value>| async move {
                handle_trio_rpc(s, role, req).await
            }),
        )
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn parse_0x_u64(raw: Option<&Value>) -> Result<u64, String> {
    let s = raw
        .and_then(Value::as_str)
        .ok_or_else(|| "missing 0x-hex string".to_string())?;
    let hex_part = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .ok_or_else(|| format!("expected 0x prefix, got '{s}'"))?;
    u64::from_str_radix(hex_part, 16).map_err(|e| format!("invalid hex '{s}': {e}"))
}

fn normalize_0x_hash32(raw: Option<&Value>) -> Result<String, String> {
    let s = raw
        .and_then(Value::as_str)
        .ok_or_else(|| "missing payment_hash".to_string())?;
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid 32-byte payment_hash '{s}'"));
    }
    Ok(stripped.to_ascii_lowercase())
}

fn rpc_ok(id: Value, result: Value) -> axum::response::Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .into_response()
}

fn rpc_err(id: Value, code: i64, msg: impl Into<String>) -> axum::response::Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": msg.into(),
        }
    }))
    .into_response()
}

async fn handle_trio_rpc(
    state: Arc<Mutex<MockFiberTrioState>>,
    role: TrioRole,
    req: Value,
) -> axum::response::Response {
    let id = req.get("id").cloned().unwrap_or(json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut guard = state.lock().expect("trio lock");

    match (role, method) {
        (TrioRole::Buyer, "list_channels") => rpc_ok(
            id,
            json!({
                "channels": [guard.format_channel(&guard.ch_buyer_lsp, true)]
            }),
        ),
        (TrioRole::Lsp, "list_channels") => rpc_ok(
            id,
            json!({
                "channels": [
                    guard.format_channel(&guard.ch_buyer_lsp, false),
                    guard.format_channel(&guard.ch_lsp_seller, true),
                ]
            }),
        ),
        (TrioRole::Seller, "list_channels") => rpc_ok(
            id,
            json!({
                "channels": [guard.format_channel(&guard.ch_lsp_seller, false)]
            }),
        ),
        (TrioRole::Seller, "new_invoice") => {
            let amount_base = match parse_0x_u64(params.get("amount")) {
                Ok(v) if v > 0 => v,
                _ => return rpc_err(id, -32602, "invalid amount"),
            };
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let invoice_address = format!("fib1hold_{}", &ph[..16]);
            guard.hash_by_invoice.insert(invoice_address.clone(), ph.clone());
            guard.invoices_by_hash.insert(
                ph.clone(),
                MockInvoiceRecord {
                    payment_hash: ph,
                    amount_base,
                    status: "Open".to_string(),
                    tlc_expiry_unix: None,
                },
            );
            rpc_ok(
                id,
                json!({
                    "invoice_address": invoice_address,
                    "invoice": { "currency": "Fibt" }
                }),
            )
        }
        (TrioRole::Seller, "get_invoice") => {
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let Some(inv) = guard.invoices_by_hash.get(&ph) else {
                return rpc_err(id, -32004, "invoice not found");
            };
            let mut body = json!({
                "status": inv.status,
                "invoice": {
                    "status": inv.status,
                    "amount": format!("0x{:x}", inv.amount_base),
                    "payment_hash": format!("0x{}", inv.payment_hash),
                }
            });
            if let Some(exp) = inv.tlc_expiry_unix {
                body["tlc_expiry_unix"] = json!(format!("0x{:x}", exp.max(0)));
            }
            rpc_ok(id, body)
        }
        (TrioRole::Buyer, "send_payment") => {
            let invoice_addr = params
                .get("invoice")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let Some(ph) = guard.hash_by_invoice.get(&invoice_addr).cloned() else {
                return rpc_err(id, -32004, "unknown invoice");
            };
            let Some(inv_snapshot) = guard.invoices_by_hash.get(&ph).cloned() else {
                return rpc_err(id, -32004, "unknown invoice hash");
            };
            if inv_snapshot.status != "Open" {
                return rpc_err(id, -32005, "invoice is no longer Open");
            }
            let fee_base = expected_fee_base(inv_snapshot.amount_base);
            let buyer_lock_amt = inv_snapshot.amount_base.saturating_add(fee_base);
            let lsp_lock_amt = inv_snapshot.amount_base;
            if guard.ch_buyer_lsp.side_a_local < buyer_lock_amt {
                return rpc_err(id, -32010, "insufficient Buyer channel UDT liquidity");
            }
            if guard.ch_lsp_seller.side_a_local < lsp_lock_amt {
                return rpc_err(id, -32010, "insufficient LSP->Seller channel UDT liquidity");
            }

            let tlc_expiry_unix = current_unix_secs().saturating_add(guard.tlc_expiry_offset_secs);
            guard.ch_buyer_lsp.side_a_local -= buyer_lock_amt;
            guard.ch_buyer_lsp.pending_tlcs.push(MockPendingTlc {
                payment_hash: ph.clone(),
                amount_base: buyer_lock_amt,
                expiry_unix: tlc_expiry_unix,
            });
            guard.ch_lsp_seller.side_a_local -= lsp_lock_amt;
            guard.ch_lsp_seller.pending_tlcs.push(MockPendingTlc {
                payment_hash: ph.clone(),
                amount_base: lsp_lock_amt,
                expiry_unix: tlc_expiry_unix,
            });

            if let Some(inv) = guard.invoices_by_hash.get_mut(&ph) {
                inv.status = "Received".to_string();
                inv.tlc_expiry_unix = Some(tlc_expiry_unix);
            }
            guard.payments_by_hash.insert(
                ph.clone(),
                MockPaymentRecord {
                    payment_hash: ph.clone(),
                    status: "Inflight".to_string(),
                    fee_base,
                    payment_preimage: None,
                },
            );

            rpc_ok(
                id,
                json!({
                    "payment_hash": format!("0x{ph}"),
                    "status": "Inflight",
                    "fee": format!("0x{:x}", fee_base),
                }),
            )
        }
        (TrioRole::Buyer, "get_payment") => {
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let Some(pay) = guard.payments_by_hash.get(&ph) else {
                return rpc_err(id, -32004, "payment not found");
            };
            let mut body = json!({
                "payment_hash": format!("0x{}", pay.payment_hash),
                "status": pay.status,
                "fee": format!("0x{:x}", pay.fee_base),
            });
            if let Some(ref pre) = pay.payment_preimage {
                body["payment_preimage"] = json!(pre);
            }
            rpc_ok(id, body)
        }
        (TrioRole::Seller, "settle_invoice") => {
            guard.captured_settle.push(params);
            rpc_err(id, -32099, "settle_invoice must not be invoked in Story 4.2 cancel/timeout test")
        }
        (TrioRole::Seller, "cancel_invoice") => {
            guard.captured_cancel.push(params.clone());
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            if let Some(inv) = guard.invoices_by_hash.get_mut(&ph) {
                inv.status = "Cancelled".to_string();
            }
            if let Some(idx) = guard
                .ch_buyer_lsp
                .pending_tlcs
                .iter()
                .position(|t| t.payment_hash == ph)
            {
                let tlc = guard.ch_buyer_lsp.pending_tlcs.remove(idx);
                guard.ch_buyer_lsp.side_a_local += tlc.amount_base;
            }
            if let Some(idx) = guard
                .ch_lsp_seller
                .pending_tlcs
                .iter()
                .position(|t| t.payment_hash == ph)
            {
                let tlc = guard.ch_lsp_seller.pending_tlcs.remove(idx);
                guard.ch_lsp_seller.side_a_local += tlc.amount_base;
            }
            if let Some(pay) = guard.payments_by_hash.get_mut(&ph) {
                pay.status = "Failed".to_string();
            }
            rpc_ok(id, json!({}))
        }
        _ => rpc_err(id, -32601, format!("unsupported RPC method '{method}'")),
    }
}

async fn direct_list_channels(http: &reqwest::Client, url: &str) -> Vec<Value> {
    let resp = http
        .post(url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "list_channels",
            "params": [{}]
        }))
        .send()
        .await
        .expect("list_channels RPC");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("list_channels json");
    body["result"]["channels"]
        .as_array()
        .expect("channels array")
        .clone()
}

fn channel_local_balance(ch: &Value) -> u64 {
    parse_0x_u64(ch.get("local_balance")).expect("local_balance hex")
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
        Err(DomainError::NotFound("payment not found".to_string()))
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

    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let _log_guard = tracing::subscriber::set_default(subscriber);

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
                store,
                repo.clone(),
                gw.clone(),
                vault.clone(),
            )
            .with_rebalance_lock(Arc::clone(&rebalance_lock))
            .with_demo_timeout_hold_duration(Duration::from_millis(40)),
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
    }
}
