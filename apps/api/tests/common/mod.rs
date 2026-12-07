#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State as AxumState;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use ed25519_dalek::SigningKey;
use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing_subscriber::fmt::MakeWriter;

use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::logging::ScrubbingWriter;
use kagidrop_api::application::config::EXAMPLE_WORKER_PRIVKEY_HEX;
use kagidrop_api::domain::crypto::sha256_hex;
use kagidrop_api::domain::models::UdtTypeScript;
use kagidrop_api::domain::pricing::{LSP_FEE_PPM, PPM_DENOMINATOR};

pub const INITIAL_DIRECTIONAL_UDT_BASE: u64 = 1_000_000_000_000;
static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);
static GLOBAL_TRACING_INIT: Once = Once::new();

struct AlwaysEnabledNoopSubscriber;

impl tracing::Subscriber for AlwaysEnabledNoopSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Ensures parallel tracing log-capture tests always capture callsites reliably after
/// `tracing::subscriber::set_default(...)` + `tracing::callsite::rebuild_interest_cache()`.
pub fn ensure_global_tracing_noop() {
    GLOBAL_TRACING_INIT.call_once(|| {
        let _ = tracing::subscriber::set_global_default(AlwaysEnabledNoopSubscriber);
    });
}

pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub fn new(prefix: &str) -> Self {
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
        std::fs::create_dir_all(&dir).expect("create temp test directory");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn test_signing_key() -> SigningKey {
    let mut seed = [0u8; 32];
    hex::decode_to_slice(EXAMPLE_WORKER_PRIVKEY_HEX, &mut seed).expect("valid key hex");
    SigningKey::from_bytes(&seed)
}

pub fn make_sample_png_bytes() -> Vec<u8> {
    let mut img = RgbaImage::new(16, 16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 16) as u8, (y * 16) as u8, 200, 255]);
    }
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(&img, 16, 16, ExtendedColorType::Rgba8)
        .expect("encode sample png");
    buf
}

pub async fn read_http_json(
    resp: axum::response::Response,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1_048_576)
        .await
        .expect("read body");
    let json = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
}

#[derive(Clone)]
pub struct SharedBufferMakeWriter(pub Arc<Mutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for SharedBufferMakeWriter {
    type Writer = ScrubbingWriter<SharedVecSink>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(SharedVecSink(Arc::clone(&self.0)))
    }
}

pub struct SharedVecSink(pub Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedVecSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SseFrame {
    pub event: String,
    pub data: String,
}

pub async fn next_sse_frame(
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

#[derive(Clone, Debug)]
pub struct MockPendingTlc {
    pub payment_hash: String,
    pub amount_base: u64,
    pub expiry_unix: i64,
}

#[derive(Clone, Debug)]
pub struct MockChannel {
    pub channel_id: String,
    pub side_a_local: u64,
    pub side_b_local: u64,
    pub pending_tlcs: Vec<MockPendingTlc>,
}

#[derive(Clone, Debug)]
pub struct MockInvoiceRecord {
    pub payment_hash: String,
    pub amount_base: u64,
    pub status: String,
    pub tlc_expiry_unix: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct MockPaymentRecord {
    pub payment_hash: String,
    pub status: String,
    pub fee_base: u64,
    pub payment_preimage: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub enum MockNodeInfoMode {
    #[default]
    Unsupported,
    Ok,
    Delay(Duration),
    Error(String),
    MalformedJson,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MockReverseRebalanceMode {
    #[default]
    ImmediateSuccess,
    InflightThenSuccess,
    InflightThenFail,
    ImmediateFail,
}

#[derive(Clone, Debug, Default)]
pub struct MockNodeRpcBehavior {
    pub list_channels_delay: Option<Duration>,
    pub list_channels_error: Option<String>,
    pub node_info_mode: MockNodeInfoMode,
    pub reverse_rebalance_error: Option<String>,
    pub reverse_rebalance_delay: Option<Duration>,
    pub reverse_rebalance_mode: MockReverseRebalanceMode,
}

pub struct MockFiberTrioState {
    pub udt_type_script: UdtTypeScript,
    pub ch_buyer_lsp: MockChannel,
    pub ch_lsp_seller: MockChannel,
    pub invoices_by_hash: HashMap<String, MockInvoiceRecord>,
    pub hash_by_invoice: HashMap<String, String>,
    pub payments_by_hash: HashMap<String, MockPaymentRecord>,
    pub buyer_invoices_by_hash: HashMap<String, MockInvoiceRecord>,
    pub buyer_hash_by_invoice: HashMap<String, String>,
    pub buyer_preimage_by_hash: HashMap<String, String>,
    pub seller_payments_by_hash: HashMap<String, MockPaymentRecord>,
    pub seller_poll_remaining: HashMap<String, u8>,
    pub captured_settle: Vec<Value>,
    pub captured_cancel: Vec<Value>,
    pub captured_buyer_cancels: Vec<Value>,
    pub captured_reverse_rebalances: Vec<u64>,
    pub tlc_expiry_offset_secs: i64,
    pub allow_settle: bool,
    pub buyer_behavior: MockNodeRpcBehavior,
    pub lsp_behavior: MockNodeRpcBehavior,
    pub seller_behavior: MockNodeRpcBehavior,
}

impl MockFiberTrioState {
    pub fn new(udt_type_script: UdtTypeScript) -> Self {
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
            buyer_invoices_by_hash: HashMap::new(),
            buyer_hash_by_invoice: HashMap::new(),
            buyer_preimage_by_hash: HashMap::new(),
            seller_payments_by_hash: HashMap::new(),
            seller_poll_remaining: HashMap::new(),
            captured_settle: Vec::new(),
            captured_cancel: Vec::new(),
            captured_buyer_cancels: Vec::new(),
            captured_reverse_rebalances: Vec::new(),
            tlc_expiry_offset_secs: 3_600,
            allow_settle: false,
            buyer_behavior: MockNodeRpcBehavior::default(),
            lsp_behavior: MockNodeRpcBehavior::default(),
            seller_behavior: MockNodeRpcBehavior::default(),
        }
    }

    pub fn behavior_mut(&mut self, role: TrioRole) -> &mut MockNodeRpcBehavior {
        match role {
            TrioRole::Buyer => &mut self.buyer_behavior,
            TrioRole::Lsp => &mut self.lsp_behavior,
            TrioRole::Seller => &mut self.seller_behavior,
        }
    }

    pub fn set_tlc_expiry_offset_secs(&mut self, offset: i64) {
        self.tlc_expiry_offset_secs = offset;
    }

    pub fn set_allow_settle(&mut self, allow: bool) {
        self.allow_settle = allow;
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

pub struct MockFiberTrio {
    pub state: Arc<Mutex<MockFiberTrioState>>,
    pub buyer_url: String,
    pub lsp_url: String,
    pub seller_url: String,
    handles: Vec<JoinHandle<()>>,
}

impl MockFiberTrio {
    pub async fn spawn(udt_type_script: UdtTypeScript) -> Self {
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

    pub fn client(&self, udt_type_script: UdtTypeScript) -> FnnRpcClient {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrioRole {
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
            post(
                move |AxumState(s): AxumState<Arc<Mutex<MockFiberTrioState>>>, Json(req): Json<Value>| async move {
                    handle_trio_rpc(s, role, req).await
                },
            ),
        )
        .with_state(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

pub fn parse_0x_u64(raw: Option<&Value>) -> Result<u64, String> {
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

pub fn expected_fee_base(net_udt_base: u64) -> u64 {
    let fee_u128 =
        (u128::from(net_udt_base) * u128::from(LSP_FEE_PPM)).div_ceil(u128::from(PPM_DENOMINATOR));
    u64::try_from(fee_u128).expect("fee fits u64")
}

fn format_payment_json(pay: &MockPaymentRecord) -> Value {
    let mut body = json!({
        "payment_hash": format!("0x{}", pay.payment_hash),
        "status": pay.status,
        "fee": format!("0x{:x}", pay.fee_base),
    });
    if let Some(ref pre) = pay.payment_preimage {
        body["payment_preimage"] = json!(pre);
    }
    body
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

    let behavior = {
        let guard = state.lock().expect("trio lock");
        match role {
            TrioRole::Buyer => guard.buyer_behavior.clone(),
            TrioRole::Lsp => guard.lsp_behavior.clone(),
            TrioRole::Seller => guard.seller_behavior.clone(),
        }
    };

    if method == "list_channels" {
        if let Some(delay) = behavior.list_channels_delay {
            tokio::time::sleep(delay).await;
        }
        if let Some(err_msg) = behavior.list_channels_error {
            return rpc_err(id, -32050, err_msg);
        }
    } else if matches!(role, TrioRole::Seller) && method == "send_payment" {
        if let Some(delay) = behavior.reverse_rebalance_delay {
            tokio::time::sleep(delay).await;
        }
    } else if method == "node_info" {
        match behavior.node_info_mode {
            MockNodeInfoMode::Unsupported => {
                return rpc_err(id, -32601, "unsupported RPC method 'node_info'");
            }
            MockNodeInfoMode::Ok => {
                return rpc_ok(id, json!({ "version": "0.11.0-rc1", "currency": "Fibt" }));
            }
            MockNodeInfoMode::Delay(delay) => {
                tokio::time::sleep(delay).await;
                return rpc_ok(id, json!({ "version": "0.11.0-rc1", "currency": "Fibt" }));
            }
            MockNodeInfoMode::Error(err_msg) => {
                return rpc_err(id, -32050, err_msg);
            }
            MockNodeInfoMode::MalformedJson => {
                return (StatusCode::OK, "{malformed-node-info-json").into_response();
            }
        }
    }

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
        (TrioRole::Buyer, "new_invoice") => {
            if let Some(err_msg) = guard.buyer_behavior.reverse_rebalance_error.clone() {
                return rpc_err(id, -32050, err_msg);
            }
            if params.get("currency").and_then(Value::as_str) != Some("Fibt") {
                return rpc_err(id, -32602, "rebalance currency must be Fibt");
            }
            if params.get("hash_algorithm").and_then(Value::as_str) != Some("sha256") {
                return rpc_err(id, -32602, "rebalance hash_algorithm must be sha256");
            }
            let expected_udt = serde_json::to_value(&guard.udt_type_script).unwrap();
            if params.get("udt_type_script") != Some(&expected_udt) {
                return rpc_err(id, -32602, "rebalance udt_type_script mismatch");
            }
            let amount_base = match parse_0x_u64(params.get("amount")) {
                Ok(v) if v > 0 => v,
                _ => return rpc_err(id, -32602, "invalid amount"),
            };
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let preimage_hex = match normalize_0x_hash32(params.get("payment_preimage")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let Ok(preimage_bytes) = hex::decode(&preimage_hex) else {
                return rpc_err(id, -32602, "invalid payment_preimage hex");
            };
            if sha256_hex(&preimage_bytes) != ph {
                return rpc_err(id, -32602, "payment_preimage SHA-256 mismatch");
            }
            let invoice_address = format!("fib1rev_{}", &ph[..16]);
            guard
                .buyer_hash_by_invoice
                .insert(invoice_address.clone(), ph.clone());
            guard
                .buyer_preimage_by_hash
                .insert(ph.clone(), format!("0x{preimage_hex}"));
            guard.buyer_invoices_by_hash.insert(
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
        (TrioRole::Buyer, "cancel_invoice") => {
            guard.captured_buyer_cancels.push(params.clone());
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            if let Some(inv) = guard.buyer_invoices_by_hash.get_mut(&ph) {
                inv.status = "Cancelled".to_string();
            }
            rpc_ok(id, json!({}))
        }
        (TrioRole::Seller, "send_payment") => {
            if let Some(err_msg) = guard
                .seller_behavior
                .reverse_rebalance_error
                .clone()
                .or_else(|| guard.lsp_behavior.reverse_rebalance_error.clone())
            {
                return rpc_err(id, -32050, err_msg);
            }
            let invoice_addr = params
                .get("invoice")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let Some(ph) = guard.buyer_hash_by_invoice.get(&invoice_addr).cloned() else {
                return rpc_err(id, -32004, "unknown buyer rebalance invoice");
            };
            let Some(inv_snapshot) = guard.buyer_invoices_by_hash.get(&ph).cloned() else {
                return rpc_err(id, -32004, "unknown buyer rebalance invoice hash");
            };
            if inv_snapshot.status != "Open" {
                return rpc_err(id, -32005, "buyer invoice is no longer Open");
            }
            let fee_base = expected_fee_base(inv_snapshot.amount_base);
            if let Ok(max_fee) = parse_0x_u64(params.get("max_fee_amount"))
                && fee_base > max_fee
            {
                return rpc_err(id, -32011, "reverse rebalance fee exceeds max_fee_amount");
            }
            if !matches!(parse_0x_u64(params.get("max_fee_rate")), Ok(rate) if rate > 0) {
                return rpc_err(id, -32602, "max_fee_rate must be positive");
            }
            let mode = guard.seller_behavior.reverse_rebalance_mode.clone();
            match mode {
                MockReverseRebalanceMode::ImmediateFail => {
                    guard.seller_payments_by_hash.insert(
                        ph.clone(),
                        MockPaymentRecord {
                            payment_hash: ph.clone(),
                            status: "Failed".to_string(),
                            fee_base,
                            payment_preimage: None,
                        },
                    );
                    rpc_ok(
                        id,
                        json!({
                            "payment_hash": format!("0x{ph}"),
                            "status": "Failed",
                            "fee": format!("0x{:x}", fee_base),
                        }),
                    )
                }
                MockReverseRebalanceMode::InflightThenSuccess
                | MockReverseRebalanceMode::InflightThenFail => {
                    guard.seller_poll_remaining.insert(ph.clone(), 2);
                    guard.seller_payments_by_hash.insert(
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
                MockReverseRebalanceMode::ImmediateSuccess => {
                    let seller_debit = inv_snapshot.amount_base.saturating_add(fee_base);
                    let buyer_credit = inv_snapshot.amount_base;
                    if guard.ch_lsp_seller.side_b_local < seller_debit {
                        return rpc_err(id, -32010, "insufficient Seller channel UDT liquidity");
                    }
                    if guard.ch_buyer_lsp.side_b_local < buyer_credit {
                        return rpc_err(
                            id,
                            -32010,
                            "insufficient LSP->Buyer channel UDT liquidity",
                        );
                    }

                    guard.ch_lsp_seller.side_b_local -= seller_debit;
                    guard.ch_lsp_seller.side_a_local += seller_debit;
                    guard.ch_buyer_lsp.side_b_local -= buyer_credit;
                    guard.ch_buyer_lsp.side_a_local += buyer_credit;

                    if let Some(inv) = guard.buyer_invoices_by_hash.get_mut(&ph) {
                        inv.status = "Paid".to_string();
                    }
                    let pre = guard.buyer_preimage_by_hash.get(&ph).cloned();
                    guard.seller_payments_by_hash.insert(
                        ph.clone(),
                        MockPaymentRecord {
                            payment_hash: ph.clone(),
                            status: "Success".to_string(),
                            fee_base,
                            payment_preimage: pre.clone(),
                        },
                    );
                    guard.captured_reverse_rebalances.push(buyer_credit);

                    rpc_ok(
                        id,
                        json!({
                            "payment_hash": format!("0x{ph}"),
                            "status": "Success",
                            "fee": format!("0x{:x}", fee_base),
                            "payment_preimage": pre,
                        }),
                    )
                }
            }
        }
        (TrioRole::Seller, "get_payment") => {
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let remaining = guard.seller_poll_remaining.get(&ph).copied().unwrap_or(0);
            if remaining > 1 {
                guard.seller_poll_remaining.insert(ph.clone(), remaining - 1);
            } else if remaining == 1 {
                guard.seller_poll_remaining.remove(&ph);
                let mode = guard.seller_behavior.reverse_rebalance_mode.clone();
                if mode == MockReverseRebalanceMode::InflightThenSuccess {
                    if let Some(inv_snapshot) = guard.buyer_invoices_by_hash.get(&ph).cloned() {
                        let fee_base = expected_fee_base(inv_snapshot.amount_base);
                        let seller_debit = inv_snapshot.amount_base.saturating_add(fee_base);
                        let buyer_credit = inv_snapshot.amount_base;
                        if guard.ch_lsp_seller.side_b_local >= seller_debit
                            && guard.ch_buyer_lsp.side_b_local >= buyer_credit
                        {
                            guard.ch_lsp_seller.side_b_local -= seller_debit;
                            guard.ch_lsp_seller.side_a_local += seller_debit;
                            guard.ch_buyer_lsp.side_b_local -= buyer_credit;
                            guard.ch_buyer_lsp.side_a_local += buyer_credit;
                            if let Some(inv) = guard.buyer_invoices_by_hash.get_mut(&ph) {
                                inv.status = "Paid".to_string();
                            }
                            let pre = guard.buyer_preimage_by_hash.get(&ph).cloned();
                            if let Some(pay) = guard.seller_payments_by_hash.get_mut(&ph) {
                                pay.status = "Success".to_string();
                                pay.payment_preimage = pre;
                            }
                            guard.captured_reverse_rebalances.push(buyer_credit);
                        } else if let Some(pay) = guard.seller_payments_by_hash.get_mut(&ph) {
                            pay.status = "Failed".to_string();
                        }
                    }
                } else if mode == MockReverseRebalanceMode::InflightThenFail
                    && let Some(pay) = guard.seller_payments_by_hash.get_mut(&ph)
                {
                    pay.status = "Failed".to_string();
                }
            }
            let Some(pay) = guard.seller_payments_by_hash.get(&ph) else {
                return rpc_err(id, -32004, "payment not found");
            };
            rpc_ok(id, format_payment_json(pay))
        }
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
            guard
                .hash_by_invoice
                .insert(invoice_address.clone(), ph.clone());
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
            rpc_ok(id, format_payment_json(pay))
        }
        (TrioRole::Seller, "settle_invoice") => {
            guard.captured_settle.push(params.clone());
            if !guard.allow_settle {
                return rpc_err(
                    id,
                    -32099,
                    "settle_invoice must not be invoked in Story 4.2 cancel/timeout test",
                );
            }
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let preimage_hex = match normalize_0x_hash32(params.get("payment_preimage")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let Ok(preimage_bytes) = hex::decode(&preimage_hex) else {
                return rpc_err(id, -32602, "invalid payment_preimage hex");
            };
            if sha256_hex(&preimage_bytes) != ph {
                return rpc_err(id, -32602, "payment_preimage SHA-256 mismatch");
            }
            let Some(inv) = guard.invoices_by_hash.get_mut(&ph) else {
                return rpc_err(id, -32004, "invoice not found");
            };
            if inv.status != "Received" {
                return rpc_err(id, -32005, "invoice is not in Received status");
            }
            inv.status = "Paid".to_string();

            if let Some(idx) = guard
                .ch_buyer_lsp
                .pending_tlcs
                .iter()
                .position(|t| t.payment_hash == ph)
            {
                let tlc = guard.ch_buyer_lsp.pending_tlcs.remove(idx);
                guard.ch_buyer_lsp.side_b_local += tlc.amount_base;
            }
            if let Some(idx) = guard
                .ch_lsp_seller
                .pending_tlcs
                .iter()
                .position(|t| t.payment_hash == ph)
            {
                let tlc = guard.ch_lsp_seller.pending_tlcs.remove(idx);
                guard.ch_lsp_seller.side_b_local += tlc.amount_base;
            }
            if let Some(pay) = guard.payments_by_hash.get_mut(&ph) {
                pay.status = "Success".to_string();
                pay.payment_preimage = Some(format!("0x{preimage_hex}"));
            }
            rpc_ok(id, json!({}))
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

pub async fn direct_list_channels(http: &reqwest::Client, url: &str) -> Vec<Value> {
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

pub fn channel_local_balance(ch: &Value) -> u64 {
    parse_0x_u64(ch.get("local_balance")).expect("local_balance hex")
}
