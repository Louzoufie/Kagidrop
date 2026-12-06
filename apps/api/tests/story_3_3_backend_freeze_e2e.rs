use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use axum::{Json, response::IntoResponse};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage, codecs::png::PngEncoder};
use reqwest::Response as HttpResponse;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use zeroize::Zeroizing;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::{build_router_with_drop_service, build_router_with_services};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::logging::ScrubbingWriter;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::drop_service::DropService;
use kagidrop_api::application::state_coordinator::DropStateCoordinator;
use kagidrop_api::domain::attest::verify_manifest_signature;
use kagidrop_api::domain::crypto::{HKDF_INFO_AES_256_GCM_V1, decode_salt_b64url, sha256_hex};
use kagidrop_api::domain::models::{
    AttestationManifest, DropId, UdtTypeScript,
};
use kagidrop_api::domain::ports::{DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::domain::pricing::{LSP_FEE_PPM, PPM_DENOMINATOR};
use kagidrop_api::workers::settlement_watcher::SettlementWatcher;

const INITIAL_DIRECTIONAL_UDT_BASE: u64 = 1_000_000_000_000;
const PNG_SECRET_SENTINEL: &str = "KAGIDROP_E2E_PNG_SECRET_SENTINEL_2026";
const ZIP_SECRET_SENTINEL: &str = "KAGIDROP_E2E_ZIP_SECRET_SENTINEL_2026";
const CUTOFF_SECRET_SENTINEL: &str = "KAGIDROP_E2E_CUTOFF_SECRET_SENTINEL_2026";
const VAULT_SECRET_SENTINEL: &str = "KAGIDROP_E2E_VAULT_UNREVEALED_SENTINEL_2026";
const TTL_SECRET_SENTINEL: &str = "KAGIDROP_E2E_TTL_PURGE_SENTINEL_2026";

struct TempDirGuard(PathBuf);

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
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

    fn path(&self) -> &Path {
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

    fn stop_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        self.stop_and_wait();
    }
}

type LogSinkBuf = Arc<Mutex<Vec<u8>>>;

static GLOBAL_TEST_LOG_SINK: OnceLock<Mutex<Option<LogSinkBuf>>> = OnceLock::new();

fn global_log_sink() -> &'static Mutex<Option<LogSinkBuf>> {
    GLOBAL_TEST_LOG_SINK.get_or_init(|| Mutex::new(None))
}

#[derive(Clone)]
struct GlobalTestBufferWriter;

impl Write for GlobalTestBufferWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if let Some(buf) = global_log_sink()
            .lock()
            .expect("global log sink lock")
            .as_ref()
        {
            buf.lock().expect("log buffer mutex").extend_from_slice(data);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct GlobalTestScrubbingMakeWriter;

impl<'a> MakeWriter<'a> for GlobalTestScrubbingMakeWriter {
    type Writer = ScrubbingWriter<GlobalTestBufferWriter>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(GlobalTestBufferWriter)
    }
}

struct ScopedGlobalLogCapture {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl ScopedGlobalLogCapture {
    fn install() -> Self {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .json()
                .with_max_level(tracing::Level::DEBUG)
                .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
                .with_current_span(false)
                .with_writer(GlobalTestScrubbingMakeWriter)
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            tracing::callsite::rebuild_interest_cache();
        });
        let buf = Arc::new(Mutex::new(Vec::new()));
        *global_log_sink().lock().expect("global log sink lock") = Some(Arc::clone(&buf));
        Self { buf }
    }

    fn take_string(&self) -> String {
        String::from_utf8_lossy(&self.buf.lock().expect("log buffer mutex")).to_string()
    }
}

impl Drop for ScopedGlobalLogCapture {
    fn drop(&mut self) {
        *global_log_sink().lock().expect("global log sink lock") = None;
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
    hex::decode_to_slice(EXAMPLE_WORKER_PRIVKEY_HEX, &mut seed).expect("valid example privkey hex");
    SigningKey::from_bytes(&seed)
}

fn test_pubkey_hex() -> String {
    hex::encode(test_signing_key().verifying_key().to_bytes())
}

fn default_test_udt_script() -> UdtTypeScript {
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

// =============================================================================
// Stateful 3-Node HTTP JSON-RPC Fiber Trio Simulator (`Buyer -> KagiDrop_LSP -> Seller`)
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
    captured_new_invoice: Vec<Value>,
    captured_send_payment: Vec<Value>,
    captured_settle: Vec<Value>,
    captured_cancel: Vec<Value>,
    tlc_expiry_offset_secs: i64,
    new_invoice_gate: Option<(Arc<Notify>, Arc<Notify>)>,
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
            captured_new_invoice: Vec::new(),
            captured_send_payment: Vec::new(),
            captured_settle: Vec::new(),
            captured_cancel: Vec::new(),
            tlc_expiry_offset_secs: 3_600,
            new_invoice_gate: None,
        }
    }

    fn set_tlc_expiry_offset_secs(&mut self, offset: i64) {
        self.tlc_expiry_offset_secs = offset;
    }

    fn set_new_invoice_gate(&mut self, entered: Arc<Notify>, proceed: Arc<Notify>) {
        self.new_invoice_gate = Some((entered, proceed));
    }

    fn clear_new_invoice_gate(&mut self) {
        self.new_invoice_gate = None;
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
        .expect("construct FnnRpcClient for MockFiberTrio")
    }
}

impl Drop for MockFiberTrio {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            handle.abort();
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
    let addr = listener.local_addr().expect("mock Fiber local_addr");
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

    if matches!(role, TrioRole::Seller) && method == "new_invoice" {
        let gate = state.lock().expect("trio lock").new_invoice_gate.clone();
        if let Some((entered, proceed)) = gate {
            entered.notify_one();
            proceed.notified().await;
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
        (TrioRole::Seller, "new_invoice") => {
            if params.get("payment_preimage").is_some_and(|v| !v.is_null()) {
                return rpc_err(
                    id,
                    -32602,
                    "Seller Hold Invoice new_invoice must omit payment_preimage",
                );
            }
            if params.get("currency").and_then(Value::as_str) != Some("Fibt") {
                return rpc_err(id, -32602, "currency must be Fibt");
            }
            if params.get("hash_algorithm").and_then(Value::as_str) != Some("sha256") {
                return rpc_err(id, -32602, "hash_algorithm must be sha256");
            }
            if params.get("final_expiry_delta").and_then(Value::as_str) != Some("0x36ee800") {
                return rpc_err(id, -32602, "final_expiry_delta must be 0x36ee800");
            }
            let amount_base = match parse_0x_u64(params.get("amount")) {
                Ok(v) if v > 0 => v,
                _ => return rpc_err(id, -32602, "invalid amount"),
            };
            match parse_0x_u64(params.get("expiry")) {
                Ok(v) if v > 0 => {}
                _ => return rpc_err(id, -32602, "expiry must be positive 0x-hex"),
            }
            let Some(udt_param) = params.get("udt_type_script") else {
                return rpc_err(id, -32602, "udt_type_script must be provided");
            };
            let matches_udt = udt_param["code_hash"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(&guard.udt_type_script.code_hash))
                && udt_param["hash_type"]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&guard.udt_type_script.hash_type))
                && udt_param["args"]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&guard.udt_type_script.args));
            if !matches_udt {
                return rpc_err(id, -32602, "udt_type_script mismatch");
            }
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };

            let invoice_address = format!("fib1hold_{}", &ph[..16]);
            guard.captured_new_invoice.push(params);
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
            let max_fee_amount = match parse_0x_u64(params.get("max_fee_amount")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            if max_fee_amount < fee_base.saturating_add(1_000) {
                return rpc_err(
                    id,
                    -32602,
                    format!("max_fee_amount {max_fee_amount} below required fee+headroom"),
                );
            }
            if params.get("max_fee_rate").and_then(Value::as_str) != Some("0x10") {
                return rpc_err(id, -32602, "max_fee_rate must be 0x10");
            }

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
            guard.captured_send_payment.push(params);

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
            guard.captured_settle.push(params.clone());
            let ph = match normalize_0x_hash32(params.get("payment_hash")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let pre_hex = match normalize_0x_hash32(params.get("payment_preimage")) {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let pre_bytes = hex::decode(&pre_hex).expect("validated 64 hex");
            let computed_hash = hex::encode(Sha256::digest(&pre_bytes));
            if computed_hash != ph {
                return rpc_err(id, -32602, "payment_preimage SHA-256 mismatch");
            }

            let Some(inv) = guard.invoices_by_hash.get_mut(&ph) else {
                return rpc_err(id, -32004, "invoice not found");
            };
            if inv.status != "Received" {
                return rpc_err(id, -32005, "invoice is not Received");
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
                pay.payment_preimage = Some(format!("0x{pre_hex}"));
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

// =============================================================================
// Direct JSON-RPC `list_channels` Snapshot & Delta Helpers
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrioChannelSnapshot {
    buyer_local_sum: u64,
    lsp_local_sum: u64,
    seller_local_sum: u64,
}

async fn direct_rpc_list_channels_local_sum(
    http: &reqwest::Client,
    rpc_url: &str,
    expected_udt: &UdtTypeScript,
) -> u64 {
    let resp = http
        .post(rpc_url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "list_channels",
            "params": [{}]
        }))
        .send()
        .await
        .expect("direct list_channels RPC request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("list_channels JSON");
    let channels = body["result"]["channels"]
        .as_array()
        .expect("channels array");
    let mut sum = 0u64;
    for ch in channels {
        let state_str = ch["state"]
            .as_str()
            .or_else(|| ch["state"]["state_name"].as_str())
            .unwrap_or_default();
        if !matches!(state_str, "ChannelReady" | "CHANNEL_READY") {
            continue;
        }
        let script = ch
            .get("funding_udt_type_script")
            .filter(|v| !v.is_null())
            .or_else(|| ch.get("udt_type_script").filter(|v| !v.is_null()));
        let Some(script) = script else {
            continue;
        };
        let matches_script = script["code_hash"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.code_hash))
            && script["hash_type"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.hash_type))
            && script["args"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.args));
        if matches_script {
            let local = parse_0x_u64(ch.get("local_balance")).expect("0x local_balance");
            sum = sum.saturating_add(local);
        }
    }
    sum
}

async fn snapshot_trio_balances(
    http: &reqwest::Client,
    fnn_client: &FnnRpcClient,
    buyer_url: &str,
    lsp_url: &str,
    seller_url: &str,
    udt: &UdtTypeScript,
) -> TrioChannelSnapshot {
    let health = fnn_client.node_health().await;
    assert_eq!(health.len(), 3, "expected 3 Fiber nodes in node_health");
    for node in &health {
        assert!(node.online, "node {} must be online", node.name);
        assert!(
            !node.channels.is_empty(),
            "node {} must have at least one ready UDT channel",
            node.name
        );
    }

    let sum_health = |name: &str| -> u64 {
        health
            .iter()
            .find(|n| n.name == name)
            .expect("node in node_health")
            .channels
            .iter()
            .map(|c| c.local_balance_base)
            .sum()
    };

    let buyer_health = sum_health("Buyer");
    let lsp_health = sum_health("KagiDrop_LSP");
    let seller_health = sum_health("Seller");

    let buyer_direct = direct_rpc_list_channels_local_sum(http, buyer_url, udt).await;
    let lsp_direct = direct_rpc_list_channels_local_sum(http, lsp_url, udt).await;
    let seller_direct = direct_rpc_list_channels_local_sum(http, seller_url, udt).await;

    assert_eq!(buyer_health, buyer_direct, "Buyer health vs direct RPC");
    assert_eq!(lsp_health, lsp_direct, "LSP health vs direct RPC");
    assert_eq!(seller_health, seller_direct, "Seller health vs direct RPC");

    TrioChannelSnapshot {
        buyer_local_sum: buyer_direct,
        lsp_local_sum: lsp_direct,
        seller_local_sum: seller_direct,
    }
}

async fn snapshot_trio_balances_settled(
    http: &reqwest::Client,
    fnn_client: &FnnRpcClient,
    trio: &TrioEndpoints<'_>,
    pre_snap: &TrioChannelSnapshot,
    net_udt_base: u64,
    expected_fee: u64,
    is_live_mode: bool,
) -> TrioChannelSnapshot {
    let deadline = Instant::now()
        + if is_live_mode {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(1)
        };
    loop {
        let snap = snapshot_trio_balances(
            http,
            fnn_client,
            trio.buyer_url,
            trio.lsp_url,
            trio.seller_url,
            trio.udt,
        )
        .await;
        let converged = pre_snap.buyer_local_sum.checked_sub(snap.buyer_local_sum)
            == Some(net_udt_base + expected_fee)
            && snap.lsp_local_sum.checked_sub(pre_snap.lsp_local_sum) == Some(expected_fee)
            && snap.seller_local_sum.checked_sub(pre_snap.seller_local_sum) == Some(net_udt_base);
        if converged || !is_live_mode || Instant::now() >= deadline {
            return snap;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// =============================================================================
// Live Binary Launcher & HTTP/SSE/Crypto Helpers
// =============================================================================

struct LiveBinaryHandle {
    base_url: String,
    db_path: PathBuf,
    db_url: String,
    blobs_dir: PathBuf,
    stdout_log_path: PathBuf,
    stderr_log_path: PathBuf,
    guard: ChildKillGuard,
}

impl LiveBinaryHandle {
    async fn spawn(
        tmp_dir: &Path,
        buyer_url: &str,
        lsp_url: &str,
        seller_url: &str,
        udt: &UdtTypeScript,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let probe = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("probe ephemeral port");
        let port = probe.local_addr().expect("probe addr").port();
        drop(probe);

        let bind_addr = format!("127.0.0.1:{port}");
        let db_path = tmp_dir.join("kagidrop.db");
        let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
        let blobs_dir = tmp_dir.join("blobs");
        let stdout_log_path = tmp_dir.join("kagidrop_stdout.log");
        let stderr_log_path = tmp_dir.join("kagidrop_stderr.log");
        let stdout_file = std::fs::File::create(&stdout_log_path).expect("create stdout log");
        let stderr_file = std::fs::File::create(&stderr_log_path).expect("create stderr log");

        let udt_json = serde_json::to_string(udt).expect("serialize UDT script");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
        cmd.env("KAGIDROP_ENV", "test")
            .env("FIBER_NETWORK_CURRENCY", "Fibt")
            .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
            .env("EXPECTED_WORKER_PUBKEY_ED25519", test_pubkey_hex())
            .env("STORAGE_BACKEND", "local")
            .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
            .env("DATABASE_URL", &db_url)
            .env("BIND_ADDR", &bind_addr)
            .env("FNN_BUYER_RPC_URL", buyer_url)
            .env("FNN_LSP_RPC_URL", lsp_url)
            .env("FNN_SELLER_RPC_URL", seller_url)
            .env("UDT_TYPE_SCRIPT_JSON", &udt_json)
            .env("RATE_LIMIT_DROPS_PER_MIN", "240")
            .env("RATE_LIMIT_DROPS_BURST", "100")
            .env("RATE_LIMIT_DEMO_PAY_PER_MIN", "240")
            .env("RATE_LIMIT_DEMO_PAY_BURST", "100")
            .env("RUST_LOG", "kagidrop_api=debug,tower_http=info,info")
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().expect("spawn kagidrop-api binary");
        let base_url = format!("http://{bind_addr}");

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("reqwest readiness client");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        let mut early_exit: Option<String> = None;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                early_exit = Some(format!("exited early with {status}"));
                break;
            }
            if let Ok(resp) = client.get(format!("{base_url}/api/config")).send().await
                && resp.status() == StatusCode::OK
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let guard = ChildKillGuard::new(child);
        if !ready {
            let stdout_dump = std::fs::read_to_string(&stdout_log_path).unwrap_or_default();
            let stderr_dump = std::fs::read_to_string(&stderr_log_path).unwrap_or_default();
            panic!(
                "kagidrop-api failed readiness on {base_url} within 5s ({early_exit:?})\nstdout:\n{stdout_dump}\nstderr:\n{stderr_dump}"
            );
        }

        Self {
            base_url,
            db_path,
            db_url,
            blobs_dir,
            stdout_log_path,
            stderr_log_path,
            guard,
        }
    }

    fn stop(&mut self) {
        self.guard.stop_and_wait();
    }
}

fn build_test_config(
    tmp_dir: &Path,
    buyer_url: &str,
    lsp_url: &str,
    seller_url: &str,
    udt: &UdtTypeScript,
    overrides: &[(&str, &str)],
) -> Arc<AppConfig> {
    let db_path = tmp_dir.join("kagidrop.db");
    let blobs_dir = tmp_dir.join("blobs");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let udt_json = serde_json::to_string(udt).expect("serialize UDT script");

    let mut vars = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "test".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            test_pubkey_hex(),
        ),
        ("STORAGE_BACKEND".to_string(), "local".to_string()),
        ("DATABASE_URL".to_string(), db_url),
        (
            "LOCAL_STORAGE_DIR".to_string(),
            blobs_dir.to_string_lossy().to_string(),
        ),
        ("FNN_BUYER_RPC_URL".to_string(), buyer_url.to_string()),
        ("FNN_LSP_RPC_URL".to_string(), lsp_url.to_string()),
        ("FNN_SELLER_RPC_URL".to_string(), seller_url.to_string()),
        ("UDT_TYPE_SCRIPT_JSON".to_string(), udt_json),
        ("RATE_LIMIT_DROPS_PER_MIN".to_string(), "240".to_string()),
        ("RATE_LIMIT_DROPS_BURST".to_string(), "100".to_string()),
        ("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "240".to_string()),
        ("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "100".to_string()),
    ]);
    for (k, v) in overrides {
        vars.insert((*k).to_string(), (*v).to_string());
    }
    Arc::new(AppConfig::from_map(&vars).expect("valid test AppConfig"))
}

struct SseFrame {
    event: String,
    data: String,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn next_sse_frame(
    resp: &mut HttpResponse,
    buf: &mut Vec<u8>,
    timeout: Duration,
) -> Option<SseFrame> {
    let deadline = Instant::now() + timeout;
    loop {
        let sep = match (find_subslice(buf, b"\n\n"), find_subslice(buf, b"\r\n\r\n")) {
            (Some(a), Some(b)) => Some(if a <= b { (a, 2) } else { (b, 4) }),
            (Some(a), None) => Some((a, 2)),
            (None, Some(b)) => Some((b, 4)),
            (None, None) => None,
        };
        if let Some((sep_idx, sep_len)) = sep {
            let block = String::from_utf8_lossy(&buf[..sep_idx]).into_owned();
            buf.drain(..sep_idx + sep_len);

            let mut event = String::new();
            let mut data_lines = Vec::new();
            for line in block.lines() {
                let line = line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("event:") {
                    event = rest.trim().to_string();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_string());
                }
            }
            if !event.is_empty() || !data_lines.is_empty() {
                return Some(SseFrame {
                    event,
                    data: data_lines.join("\n"),
                });
            }
            continue;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                buf.extend_from_slice(&chunk);
            }
            _ => return None,
        }
    }
}

async fn next_status_sse_frame(
    resp: &mut HttpResponse,
    buf: &mut Vec<u8>,
    timeout: Duration,
) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let frame = next_sse_frame(resp, buf, remaining).await?;
        if frame.event == "heartbeat" {
            continue;
        }
        if frame.event == "status" {
            return serde_json::from_str(&frame.data).ok();
        }
    }
}

fn build_multipart_body(boundary: &str, fields: Vec<(&str, Option<&str>, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, filename, content) in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(fname) => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
            None => {
                body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                );
            }
        }
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

async fn post_drop_http(
    http: &reqwest::Client,
    base_url: &str,
    net_udt_base: &str,
    filename: &str,
    payload: &[u8],
) -> HttpResponse {
    let boundary = "----KagiDropStory33Boundary";
    let body = build_multipart_body(
        boundary,
        vec![
            ("net_udt_base", None, net_udt_base.as_bytes()),
            ("file", Some(filename), payload),
        ],
    );
    http.post(format!("{base_url}/api/drops"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("POST /api/drops failed for file='{filename}' price='{net_udt_base}': {e}"))
}

// =============================================================================
// Synthetic Deliverable Generators (HD 1920x1080 PNG + Multi-Entry ZIP + Bombs)
// =============================================================================

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
        }
    }
    !crc
}

fn make_png_chunk(chunk_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + payload.len());
    let len = u32::try_from(payload.len()).expect("PNG chunk fits u32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(payload);
    let mut crc_input = Vec::with_capacity(4 + payload.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(payload);
    out.extend_from_slice(&png_crc32(&crc_input).to_be_bytes());
    out
}

fn make_hd_png_with_sentinel(sentinel: &str) -> Vec<u8> {
    let width = 1_920u32;
    let height = 1_080u32;
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            (((x / 64) * 17) & 0xff) as u8,
            (((y / 64) * 23) & 0xff) as u8,
            ((((x + y) / 128) * 19) & 0xff) as u8,
            255,
        ]);
    }
    let mut encoded = Vec::new();
    PngEncoder::new(&mut encoded)
        .write_image(&img, width, height, ExtendedColorType::Rgba8)
        .expect("encode 1920x1080 PNG");

    // Inject an uncompressed PNG tEXt chunk before IEND so the plaintext sentinel exists literally.
    let iend_offset = encoded.len().checked_sub(12).expect("PNG has IEND");
    assert_eq!(&encoded[iend_offset + 4..iend_offset + 8], b"IEND");
    let mut text_payload = Vec::new();
    text_payload.extend_from_slice(b"KagiDropSentinel\0");
    text_payload.extend_from_slice(sentinel.as_bytes());
    let text_chunk = make_png_chunk(b"tEXt", &text_payload);

    let mut out = Vec::with_capacity(encoded.len() + text_chunk.len());
    out.extend_from_slice(&encoded[..iend_offset]);
    out.extend_from_slice(&text_chunk);
    out.extend_from_slice(&encoded[iend_offset..]);
    out
}

fn make_zip_with_sentinel_and_dir(sentinel: &str) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let dir_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.add_directory("assets/", dir_opts).expect("add dir");

    let stored_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer
        .start_file("assets/secret.txt", stored_opts)
        .expect("start secret.txt");
    writer
        .write_all(format!("CONFIDENTIAL_DROP_PAYLOAD:{sentinel}\n").as_bytes())
        .expect("write secret.txt");

    let deflated_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer
        .start_file("assets/diagram.svg", deflated_opts)
        .expect("start diagram.svg");
    writer
        .write_all(b"<svg xmlns='http://www.w3.org/2000/svg' width='64' height='64'><rect width='64' height='64'/></svg>")
        .expect("write diagram.svg");

    writer.finish().expect("finish zip").into_inner()
}

fn make_oversized_dim_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&make_png_chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&make_png_chunk(b"IEND", &[]));
    out
}

fn make_ratio_zip_bomb() -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("bomb.txt", opts).expect("start bomb");
    let zeros = vec![0u8; 512 * 1024];
    writer.write_all(&zeros).expect("write zeros");
    writer.finish().expect("finish bomb zip").into_inner()
}

fn make_entry_count_zip_bomb(count: usize) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for idx in 0..count {
        writer
            .start_file(format!("e/{idx:04}.txt"), opts)
            .expect("start entry");
        writer.write_all(b"x").expect("write 1 byte");
    }
    writer.finish().expect("finish many-entry zip").into_inner()
}

fn make_encrypted_flag_zip() -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("secret.txt", opts).expect("start entry");
    writer.write_all(b"encrypted_payload").expect("write");
    let mut bytes = writer.finish().expect("finish").into_inner();
    // Set general-purpose bit 0 (encrypted) in local file header (`PK\x03\x04` + 6)
    // and central directory header (`PK\x01\x02` + 8).
    bytes[6] |= 0x01;
    if let Some(cd_pos) = bytes.windows(4).position(|w| w == [0x50, 0x4b, 0x01, 0x02]) {
        bytes[cd_pos + 8] |= 0x01;
    }
    bytes
}

fn make_large_stored_zip(payload_bytes: usize) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer
        .start_file("bundle/large-asset.bin", opts)
        .expect("start large-asset.bin");
    let mut pattern = vec![0u8; 64 * 1024];
    for (idx, b) in pattern.iter_mut().enumerate() {
        *b = ((idx * 131 + 17) & 0xff) as u8;
    }
    let mut remaining = payload_bytes;
    while remaining > 0 {
        let take = remaining.min(pattern.len());
        writer.write_all(&pattern[..take]).expect("write chunk");
        remaining -= take;
    }
    writer.finish().expect("finish large zip").into_inner()
}

// =============================================================================
// Client-Equivalent HKDF-SHA256 + AES-256-GCM Decryption & Zero-Retention Scan
// =============================================================================

fn client_equivalent_decrypt_and_verify(
    ciphertext_bytes: &[u8],
    preimage_hex: &str,
    salt_b64url: &str,
    manifest: &AttestationManifest,
    expected_plaintext: &[u8],
) -> Zeroizing<[u8; 32]> {
    assert_eq!(
        sha256_hex(ciphertext_bytes),
        manifest.ciphertext_sha256,
        "ciphertext SHA-256 mismatch"
    );

    let preimage_raw = hex::decode(preimage_hex).expect("valid preimage hex");
    assert_eq!(preimage_raw.len(), 32, "preimage K must be 32 bytes");
    assert_eq!(
        hex::encode(Sha256::digest(&preimage_raw)),
        manifest.payment_hash,
        "SHA256(K) must match manifest payment_hash"
    );

    let salt = decode_salt_b64url(salt_b64url).expect("valid 16-byte #s salt");
    let hk = Hkdf::<Sha256>::new(Some(salt.as_slice()), preimage_raw.as_slice());
    let mut k_aes = Zeroizing::new([0u8; 32]);
    hk.expand(HKDF_INFO_AES_256_GCM_V1, k_aes.as_mut())
        .expect("HKDF expand");

    assert!(ciphertext_bytes.len() >= 12 + 16);
    let (nonce_bytes, ct_and_tag) = ciphertext_bytes.split_at(12);
    let nonce = Nonce::try_from(nonce_bytes).expect("12-byte AES-GCM nonce");
    let cipher = Aes256Gcm::new_from_slice(k_aes.as_slice()).expect("AES-256-GCM key");

    let mut decrypted = Zeroizing::new(ct_and_tag.to_vec());
    cipher
        .decrypt_in_place(&nonce, b"", &mut *decrypted)
        .expect("AES-256-GCM decrypt with empty AAD");

    assert_eq!(
        sha256_hex(&decrypted),
        manifest.plaintext_sha256,
        "decrypted SHA-256 must match manifest.plaintext_sha256"
    );
    assert_eq!(
        decrypted.as_slice(),
        expected_plaintext,
        "decrypted plaintext must match original bytes"
    );

    k_aes
}

struct TrackedSecret {
    label: String,
    raw: Vec<u8>,
}

impl TrackedSecret {
    fn new(label: impl Into<String>, raw: impl Into<Vec<u8>>) -> Self {
        Self {
            label: label.into(),
            raw: raw.into(),
        }
    }
}

fn percent_encode_bytes(bytes: &[u8], uppercase: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b);
        } else if uppercase {
            out.extend_from_slice(format!("%{:02X}", b).as_bytes());
        } else {
            out.extend_from_slice(format!("%{:02x}", b).as_bytes());
        }
    }
    out
}

fn percent_encode_all_bytes(bytes: &[u8], uppercase: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if uppercase {
            out.extend_from_slice(format!("%{:02X}", b).as_bytes());
        } else {
            out.extend_from_slice(format!("%{:02x}", b).as_bytes());
        }
    }
    out
}

fn expand_secret_encodings(raw: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let b64_std = STANDARD.encode(raw);
    let b64_std_nopad = STANDARD_NO_PAD.encode(raw);
    let b64_url = URL_SAFE.encode(raw);
    let b64_url_nopad = URL_SAFE_NO_PAD.encode(raw);

    let mut forms = vec![
        ("raw", raw.to_vec()),
        ("hex_lower", hex::encode(raw).into_bytes()),
        ("hex_upper", hex::encode_upper(raw).into_bytes()),
        ("base64_std", b64_std.as_bytes().to_vec()),
        ("base64_std_nopad", b64_std_nopad.as_bytes().to_vec()),
        ("base64url", b64_url.as_bytes().to_vec()),
        ("base64url_nopad", b64_url_nopad.as_bytes().to_vec()),
        ("pct_unreserved_upper", percent_encode_bytes(raw, true)),
        ("pct_unreserved_lower", percent_encode_bytes(raw, false)),
        ("pct_all_upper", percent_encode_all_bytes(raw, true)),
        ("pct_all_lower", percent_encode_all_bytes(raw, false)),
    ];

    for (tag, encoded_b64) in [
        ("pct_b64_std_upper", percent_encode_bytes(b64_std.as_bytes(), true)),
        ("pct_b64_std_lower", percent_encode_bytes(b64_std.as_bytes(), false)),
        ("pct_b64_url_upper", percent_encode_bytes(b64_url.as_bytes(), true)),
        ("pct_b64_url_lower", percent_encode_bytes(b64_url.as_bytes(), false)),
    ] {
        forms.push((tag, encoded_b64));
    }
    forms
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.len() >= needle.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn assert_zero_secret_leaks(haystack_name: &str, haystack: &[u8], secrets: &[TrackedSecret]) {
    for secret in secrets {
        assert!(
            secret.raw.len() >= 12,
            "tracked secret '{}' too short ({} bytes) for unambiguous scan",
            secret.label,
            secret.raw.len()
        );
        for (encoding_name, needle) in expand_secret_encodings(&secret.raw) {
            assert!(
                !contains_subslice(haystack, &needle),
                "ZERO-RETENTION VIOLATION: secret '{}' ({}) leaked in {}",
                secret.label,
                encoding_name,
                haystack_name
            );
        }
    }
}

fn collect_files_recursive(root: &Path, out: &mut Vec<PathBuf>) {
    if !root.exists() {
        return;
    }
    for entry in std::fs::read_dir(root).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out);
        } else {
            out.push(path);
        }
    }
}

async fn dump_sqlite_rows_bytes(db_url: &str) -> Vec<u8> {
    let repo = SqliteDropRepository::connect(db_url)
        .await
        .expect("connect sqlite for audit");
    let drops_rows = sqlx::query(
        "SELECT drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
                net_udt_base, fee_base, buyer_total_base, manifest_json,
                preview_object_key, preview_content_type, ciphertext_object_key,
                settled_preimage_hex, expiry_unix, created_at, updated_at
         FROM drops",
    )
    .fetch_all(repo.pool())
    .await
    .expect("query drops rows");

    let mut dump = String::new();
    for r in drops_rows {
        let settled_pre: Option<String> = r
            .try_get("settled_preimage_hex")
            .expect("decode settled_preimage_hex");
        dump.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            r.try_get::<String, _>("drop_id").expect("decode drop_id"),
            r.try_get::<i64, _>("is_demo").expect("decode is_demo"),
            r.try_get::<String, _>("status").expect("decode status"),
            r.try_get::<String, _>("payment_hash")
                .expect("decode payment_hash"),
            r.try_get::<String, _>("hold_invoice")
                .expect("decode hold_invoice"),
            r.try_get::<String, _>("seller_token_hash")
                .expect("decode seller_token_hash"),
            r.try_get::<String, _>("net_udt_base")
                .expect("decode net_udt_base"),
            r.try_get::<String, _>("fee_base").expect("decode fee_base"),
            r.try_get::<String, _>("buyer_total_base")
                .expect("decode buyer_total_base"),
            r.try_get::<String, _>("manifest_json")
                .expect("decode manifest_json"),
            r.try_get::<String, _>("preview_object_key")
                .expect("decode preview_object_key"),
            r.try_get::<String, _>("preview_content_type")
                .expect("decode preview_content_type"),
            r.try_get::<String, _>("ciphertext_object_key")
                .expect("decode ciphertext_object_key"),
            settled_pre.unwrap_or_default(),
            r.try_get::<i64, _>("expiry_unix")
                .expect("decode expiry_unix"),
            r.try_get::<i64, _>("created_at")
                .expect("decode created_at"),
            r.try_get::<i64, _>("updated_at")
                .expect("decode updated_at"),
        ));
    }

    let counters = repo
        .get_telemetry_counters()
        .await
        .expect("query telemetry_counters");
    dump.push_str(&format!("COUNTERS:{counters:?}\n"));
    repo.pool().close().await;
    dump.into_bytes()
}

fn read_sqlite_file_family_bytes(db_path: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm_path = PathBuf::from(format!("{}-shm", db_path.display()));
    for (label, path) in [
        ("sqlite.db", db_path.to_path_buf()),
        ("sqlite.db-wal", wal_path),
        ("sqlite.db-shm", shm_path),
    ] {
        if path.exists() {
            out.push((label, std::fs::read(&path).expect("read sqlite file bytes")));
        }
    }
    assert!(
        out.iter().any(|(label, _)| *label == "sqlite.db"),
        "expected sqlite.db file on disk"
    );
    assert!(
        out.iter().any(|(label, bytes)| *label == "sqlite.db-wal" && !bytes.is_empty()),
        "expected non-empty sqlite.db-wal file on disk before checkpoint/close"
    );
    out
}

fn audit_blobs_dir(blobs_dir: &Path, expected_drop_count: usize, secrets: &[TrackedSecret]) {
    let mut files = Vec::new();
    collect_files_recursive(blobs_dir, &mut files);
    assert_eq!(
        files.len(),
        expected_drop_count * 2,
        "expected exactly 2 blobs (preview + ciphertext) per drop under {}",
        blobs_dir.display()
    );
    for path in files {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        assert!(
            !name.contains(".tmp"),
            "stray temp file found in BlobStore: {}",
            path.display()
        );
        let bytes = std::fs::read(&path).expect("read blob file");
        assert_zero_secret_leaks(&format!("blob:{}", path.display()), &bytes, secrets);
    }
}

// =============================================================================
// Cross-Platform Peak RSS Measurement (`VmHWM` on Linux / `K32GetProcessMemoryInfo` on Windows)
// =============================================================================

#[cfg(target_os = "linux")]
fn measure_peak_rss_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb_str = rest.split_whitespace().next().expect("VmHWM kB number");
            let kb = kb_str.parse::<u64>().expect("parse VmHWM integer");
            return kb.saturating_mul(1024);
        }
    }
    panic!("VmHWM not found in /proc/self/status");
}

#[cfg(target_os = "windows")]
fn measure_peak_rss_bytes() -> u64 {
    use core::ffi::c_void;
    use std::mem::{MaybeUninit, size_of};

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmemcounters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let mut counters = MaybeUninit::<ProcessMemoryCounters>::zeroed();
    let cb = u32::try_from(size_of::<ProcessMemoryCounters>()).expect("struct fits u32");
    // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for this process and `counters`
    // points to valid writable memory of exact byte size `cb`.
    let ok = unsafe {
        let ptr = counters.as_mut_ptr();
        (*ptr).cb = cb;
        K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, cb)
    };
    assert!(ok != 0, "K32GetProcessMemoryInfo failed");
    // SAFETY: `K32GetProcessMemoryInfo` succeeded and initialized all fields.
    let counters = unsafe { counters.assume_init() };
    u64::try_from(counters.peak_working_set_size).unwrap_or(u64::MAX)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn measure_peak_rss_bytes() -> u64 {
    panic!("peak RSS measurement is only implemented for Linux (/proc/self/status) and Windows (K32GetProcessMemoryInfo)");
}

// =============================================================================
// Shared Full-Stack E2E Runner (Mode 1 Mock Trio & Mode 2 Live Fiber Forge)
// =============================================================================

struct DeliverableSpec {
    label: &'static str,
    filename: &'static str,
    payload: Vec<u8>,
    sentinel: &'static str,
    net_udt_base: u64,
    expected_preview_ct: &'static str,
}

struct ExecutedDropAudit {
    drop_id: String,
    sentinel: &'static str,
    salt_b64url: String,
    seller_token: String,
    preimage_hex: String,
    k_aes: Zeroizing<[u8; 32]>,
    fee_base: u64,
    create_resp_bytes: Vec<u8>,
    pre_settle_get_bytes: Vec<u8>,
    post_settle_get_bytes: Vec<u8>,
}

struct TrioEndpoints<'a> {
    buyer_url: &'a str,
    lsp_url: &'a str,
    seller_url: &'a str,
    udt: &'a UdtTypeScript,
}

fn assert_security_headers(headers: &reqwest::header::HeaderMap, context: &str, expect_no_cache: bool) {
    let cache_ctrl = headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        cache_ctrl.contains("no-store"),
        "{context} must include no-store Cache-Control, got '{cache_ctrl}'"
    );
    if expect_no_cache {
        assert!(
            cache_ctrl.contains("no-cache"),
            "{context} must include no-cache Cache-Control, got '{cache_ctrl}'"
        );
    }
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "{context} must set X-Content-Type-Options: nosniff"
    );
}

async fn run_full_e2e_deliverable(
    http: &reqwest::Client,
    fnn_client: &FnnRpcClient,
    base_url: &str,
    trio: &TrioEndpoints<'_>,
    spec: &DeliverableSpec,
    is_live_mode: bool,
) -> ExecutedDropAudit {
    let pubkey_hex = test_pubkey_hex();
    let expected_fee = expected_fee_base(spec.net_udt_base);

    let pre_snap = snapshot_trio_balances(
        http,
        fnn_client,
        trio.buyer_url,
        trio.lsp_url,
        trio.seller_url,
        trio.udt,
    )
    .await;

    // 1. Upload deliverable via POST /api/drops
    let upload_resp = post_drop_http(
        http,
        base_url,
        &spec.net_udt_base.to_string(),
        spec.filename,
        &spec.payload,
    )
    .await;
    assert_eq!(
        upload_resp.status(),
        StatusCode::CREATED,
        "{} POST /api/drops must return 201",
        spec.label
    );
    assert_security_headers(upload_resp.headers(), "POST /api/drops", false);
    let create_resp_bytes = upload_resp.bytes().await.expect("create drop bytes").to_vec();
    let created_json: Value = serde_json::from_slice(&create_resp_bytes).expect("create drop JSON");
    let drop_id = created_json["drop_id"]
        .as_str()
        .expect("drop_id")
        .to_string();
    let seller_token = created_json["seller_token"]
        .as_str()
        .expect("seller_token")
        .to_string();
    let salt_b64url = created_json["salt_b64url"]
        .as_str()
        .expect("salt_b64url")
        .to_string();
    let manifest: AttestationManifest =
        serde_json::from_value(created_json["manifest"].clone()).expect("manifest JSON");

    verify_manifest_signature(&manifest, &pubkey_hex).expect("valid Ed25519 JCS signature");
    assert_eq!(manifest.udt_amount, spec.net_udt_base.to_string());

    // 2. Verify GET /api/drops/{id} pre-settlement + preview delivery
    let pre_meta_resp = http
        .get(format!("{base_url}/api/drops/{drop_id}"))
        .send()
        .await
        .expect("GET /api/drops/:id pre-settlement");
    assert_eq!(pre_meta_resp.status(), StatusCode::OK);
    assert_security_headers(pre_meta_resp.headers(), "GET /api/drops/:id pre-settle", false);
    let pre_meta_bytes = pre_meta_resp.bytes().await.expect("pre-settlement bytes").to_vec();
    let pre_meta_json: Value = serde_json::from_slice(&pre_meta_bytes).expect("pre-settlement JSON");
    assert_eq!(pre_meta_json["status"], "Pending");
    assert_eq!(pre_meta_json["settled_preimage_hex"], Value::Null);
    assert_eq!(pre_meta_json["can_reissue"], Value::Bool(false));
    assert!(
        pre_meta_json.get("seller_token_hash").is_none(),
        "GET /api/drops/:id must never expose seller_token_hash"
    );
    assert!(
        pre_meta_json.get("salt_b64url").is_none(),
        "GET /api/drops/:id must never expose #s salt_b64url"
    );
    assert_eq!(pre_meta_json["fee_base"], expected_fee.to_string());
    assert_eq!(
        pre_meta_json["buyer_total_base"],
        (spec.net_udt_base + expected_fee).to_string()
    );

    let preview_url = pre_meta_json["preview_url"]
        .as_str()
        .expect("preview_url");
    let ciphertext_url = pre_meta_json["ciphertext_url"]
        .as_str()
        .expect("ciphertext_url");
    let preview_full = if preview_url.starts_with("http") {
        preview_url.to_string()
    } else {
        format!("{base_url}{preview_url}")
    };
    let ct_full = if ciphertext_url.starts_with("http") {
        ciphertext_url.to_string()
    } else {
        format!("{base_url}{ciphertext_url}")
    };

    let preview_resp = http.get(&preview_full).send().await.expect("GET preview");
    assert_eq!(preview_resp.status(), StatusCode::OK);
    assert_security_headers(preview_resp.headers(), "GET /preview", false);
    assert_eq!(
        preview_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some(spec.expected_preview_ct)
    );
    let preview_bytes = preview_resp.bytes().await.expect("preview body");
    assert_eq!(sha256_hex(&preview_bytes), manifest.preview_sha256);

    if spec.expected_preview_ct == "image/png" {
        let decoded_preview =
            image::load_from_memory(&preview_bytes).expect("preview must be valid PNG");
        assert!(
            decoded_preview.width() <= 1_920 && decoded_preview.height() <= 1_080,
            "preview dimensions exceeded 1920x1080"
        );
        assert_ne!(
            preview_bytes.as_ref(),
            spec.payload.as_slice(),
            "watermarked preview must differ from original plaintext PNG"
        );
    } else if spec.expected_preview_ct == "application/json" {
        let tree: Vec<Value> =
            serde_json::from_slice(&preview_bytes).expect("ZIP preview must be JSON array");
        let paths: Vec<&str> = tree
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(paths.contains(&"assets/secret.txt"), "ZIP tree missing secret.txt: {paths:?}");
        assert!(paths.contains(&"assets/diagram.svg"), "ZIP tree missing diagram.svg: {paths:?}");
        assert!(
            !paths.contains(&"assets/"),
            "ZIP tree must exclude directory entries: {paths:?}"
        );
    }

    // 3. Subscribe to SSE GET /api/drops/{id}/events BEFORE demo-pay
    let mut sse_resp = http
        .get(format!("{base_url}/api/drops/{drop_id}/events"))
        .send()
        .await
        .expect("GET SSE events");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_security_headers(sse_resp.headers(), "GET /events", true);
    let mut sse_buf = Vec::new();
    let init_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(1))
        .await
        .expect("initial Pending SSE snapshot within <= 1s");
    assert_eq!(init_ev["status"], "Pending");
    assert_eq!(init_ev["preimage_hex"], Value::Null);

    // 4. Trigger concurrent POST /api/drops/{id}/demo-pay requests (`tokio::join!`)
    let pay_started = Instant::now();
    let pay_url = format!("{base_url}/api/drops/{drop_id}/demo-pay");
    let (res_a, res_b) = tokio::join!(
        http.post(&pay_url).body("{}").send(),
        http.post(&pay_url).body("{}").send(),
    );
    let resp_a = res_a.expect("demo-pay A");
    let resp_b = res_b.expect("demo-pay B");
    let status_a = resp_a.status();
    let status_b = resp_b.status();
    let json_a: Value = resp_a.json().await.expect("demo-pay A JSON");
    let json_b: Value = resp_b.json().await.expect("demo-pay B JSON");

    let (win_json, dup_status, dup_json) = match (status_a, status_b) {
        (StatusCode::ACCEPTED, StatusCode::CONFLICT) => (json_a, status_b, json_b),
        (StatusCode::CONFLICT, StatusCode::ACCEPTED) => (json_b, status_a, json_a),
        other => panic!(
            "expected one 202 and one 409 from concurrent demo-pay, got {other:?}: A={json_a}, B={json_b}"
        ),
    };
    assert_eq!(win_json, json!({"status": "Inflight"}));
    assert_eq!(dup_status, StatusCode::CONFLICT);
    let dup_code = dup_json["error"]["code"].as_str().unwrap_or_default();
    assert!(
        matches!(dup_code, "ALREADY_INFLIGHT" | "STATE_CONFLICT"),
        "unexpected duplicate demo-pay error code: {dup_json}"
    );

    // 5. Verify SSE delivers Held and Settled (`preimage_hex: K`) within <= 1s of each transition
    let held_timeout = if is_live_mode {
        Duration::from_secs(10)
    } else {
        Duration::from_millis(1_500)
    };
    let held_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, held_timeout)
        .await
        .expect("Held SSE frame within SLA");
    assert_eq!(held_ev["status"], "Held");
    assert_eq!(held_ev["preimage_hex"], Value::Null);
    if !is_live_mode {
        let held_elapsed = pay_started.elapsed();
        assert!(
            held_elapsed <= Duration::from_secs(2),
            "Held transition exceeded expected SLA ({held_elapsed:?})"
        );
    }

    let settled_start = Instant::now();
    let settle_timeout = if is_live_mode {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(2)
    };
    let settled_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, settle_timeout)
        .await
        .expect("Settled SSE frame after Held");
    let settle_delta = settled_start.elapsed();
    if !is_live_mode {
        assert!(
            settle_delta <= Duration::from_secs(1),
            "Settled SSE delivery after Held exceeded 1s ({settle_delta:?})"
        );
    }
    assert_eq!(settled_ev["status"], "Settled");
    let preimage_hex = settled_ev["preimage_hex"]
        .as_str()
        .expect("Settled preimage_hex")
        .to_string();
    assert_eq!(preimage_hex.len(), 64);

    // 6. Post-settlement demo-pay returns 409 STATE_CONFLICT
    let post_pay_resp = http
        .post(&pay_url)
        .body("{}")
        .send()
        .await
        .expect("post-settled demo-pay");
    assert_eq!(post_pay_resp.status(), StatusCode::CONFLICT);
    let post_pay_json: Value = post_pay_resp.json().await.expect("post-settled JSON");
    assert_eq!(post_pay_json["error"]["code"], "STATE_CONFLICT");

    // 7. Verify KagiDrop_LSP 1.5% fee delta, Seller +net, Buyer -(net + fee_base)
    let post_snap = snapshot_trio_balances_settled(
        http,
        fnn_client,
        trio,
        &pre_snap,
        spec.net_udt_base,
        expected_fee,
        is_live_mode,
    )
    .await;
    assert_eq!(
        pre_snap.buyer_local_sum - post_snap.buyer_local_sum,
        spec.net_udt_base + expected_fee,
        "{} Buyer debit must equal net + fee_base",
        spec.label
    );
    assert_eq!(
        post_snap.lsp_local_sum - pre_snap.lsp_local_sum,
        expected_fee,
        "{} KagiDrop_LSP net delta must equal exact 1.5% fee_base",
        spec.label
    );
    assert_eq!(
        post_snap.seller_local_sum - pre_snap.seller_local_sum,
        spec.net_udt_base,
        "{} Seller credit must equal exact net_udt_base",
        spec.label
    );

    // 8. Verify GET /api/drops/{id} post-settlement & client-equivalent HKDF + AES-GCM decryption
    let post_meta_resp = http
        .get(format!("{base_url}/api/drops/{drop_id}"))
        .send()
        .await
        .expect("GET /api/drops/:id post-settlement");
    assert_eq!(post_meta_resp.status(), StatusCode::OK);
    assert_security_headers(post_meta_resp.headers(), "GET /api/drops/:id post-settle", false);
    let post_settle_get_bytes = post_meta_resp.bytes().await.expect("post-meta bytes").to_vec();
    let post_meta_json: Value = serde_json::from_slice(&post_settle_get_bytes).expect("post-meta JSON");
    assert_eq!(post_meta_json["status"], "Settled");
    assert_eq!(post_meta_json["settled_preimage_hex"], preimage_hex);

    let ct_resp = http.get(&ct_full).send().await.expect("GET ciphertext");
    assert_eq!(ct_resp.status(), StatusCode::OK);
    assert_security_headers(ct_resp.headers(), "GET /ciphertext", false);
    let ct_bytes = ct_resp.bytes().await.expect("ciphertext bytes");
    let k_aes = client_equivalent_decrypt_and_verify(
        &ct_bytes,
        &preimage_hex,
        &salt_b64url,
        &manifest,
        &spec.payload,
    );

    ExecutedDropAudit {
        drop_id,
        sentinel: spec.sentinel,
        salt_b64url,
        seller_token,
        preimage_hex,
        k_aes,
        fee_base: expected_fee,
        create_resp_bytes,
        pre_settle_get_bytes: pre_meta_bytes,
        post_settle_get_bytes,
    }
}

// =============================================================================
// Mode 1 Tests (Unconditional in `cargo test`)
// =============================================================================

#[tokio::test]
async fn mode1_full_e2e_hd_png_and_zip_settlement_decryption_and_zero_retention_audit() {
    let tmp = TempDirGuard::new("story33_e2e_full");
    let udt = default_test_udt_script();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let fnn_client = trio.client(udt.clone());
    let mut bin = LiveBinaryHandle::spawn(
        tmp.path(),
        &trio.buyer_url,
        &trio.lsp_url,
        &trio.seller_url,
        &udt,
        &[],
    )
    .await;

    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("http client");

    let png_spec = DeliverableSpec {
        label: "HD_PNG",
        filename: "hero-artwork.png",
        payload: make_hd_png_with_sentinel(PNG_SECRET_SENTINEL),
        sentinel: PNG_SECRET_SENTINEL,
        net_udt_base: 25_000_000,
        expected_preview_ct: "image/png",
    };
    let zip_spec = DeliverableSpec {
        label: "ZIP_ARCHIVE",
        filename: "creator-bundle.zip",
        payload: make_zip_with_sentinel_and_dir(ZIP_SECRET_SENTINEL),
        sentinel: ZIP_SECRET_SENTINEL,
        net_udt_base: 40_000_000,
        expected_preview_ct: "application/json",
    };

    let endpoints = TrioEndpoints {
        buyer_url: &trio.buyer_url,
        lsp_url: &trio.lsp_url,
        seller_url: &trio.seller_url,
        udt: &udt,
    };
    let png_audit = run_full_e2e_deliverable(
        &http,
        &fnn_client,
        &bin.base_url,
        &endpoints,
        &png_spec,
        false,
    )
    .await;
    let zip_audit = run_full_e2e_deliverable(
        &http,
        &fnn_client,
        &bin.base_url,
        &endpoints,
        &zip_spec,
        false,
    )
    .await;

    // Stop binary before reading SQLite raw .db / -wal / -shm bytes (BEFORE opening/closing pool!).
    bin.stop();

    // Multi-encoding zero-retention audit across SQLite, blobs/, GET responses, and tracing logs.
    let mut non_preimage_secrets = Vec::new();
    let mut blob_and_log_secrets = Vec::new();
    let mut seller_token_hashes = Vec::new();

    for audit in [&png_audit, &zip_audit] {
        let salt_raw = decode_salt_b64url(&audit.salt_b64url).expect("salt raw");
        let k_raw = hex::decode(&audit.preimage_hex).expect("k raw");
        seller_token_hashes.push(TrackedSecret::new(
            format!("{}:seller_token_hash", audit.drop_id),
            sha256_hex(audit.seller_token.as_bytes()).into_bytes(),
        ));

        for s in [
            TrackedSecret::new(format!("{}:plaintext_sentinel", audit.drop_id), audit.sentinel.as_bytes().to_vec()),
            TrackedSecret::new(format!("{}:salt_raw", audit.drop_id), salt_raw.to_vec()),
            TrackedSecret::new(format!("{}:salt_b64url", audit.drop_id), audit.salt_b64url.as_bytes().to_vec()),
            TrackedSecret::new(format!("{}:k_aes", audit.drop_id), audit.k_aes.to_vec()),
            TrackedSecret::new(format!("{}:seller_token", audit.drop_id), audit.seller_token.as_bytes().to_vec()),
        ] {
            non_preimage_secrets.push(TrackedSecret::new(s.label.clone(), s.raw.clone()));
            blob_and_log_secrets.push(s);
        }
        blob_and_log_secrets.push(TrackedSecret::new(
            format!("{}:settled_preimage_k", audit.drop_id),
            k_raw,
        ));
    }

    // 1. Pre-settlement and post-settlement HTTP GET /api/drops/{id} payloads
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (PNG pre-settle)",
        &png_audit.pre_settle_get_bytes,
        &blob_and_log_secrets,
    );
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (PNG pre-settle seller_token_hash)",
        &png_audit.pre_settle_get_bytes,
        &seller_token_hashes,
    );
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (ZIP pre-settle)",
        &zip_audit.pre_settle_get_bytes,
        &blob_and_log_secrets,
    );
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (ZIP pre-settle seller_token_hash)",
        &zip_audit.pre_settle_get_bytes,
        &seller_token_hashes,
    );
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (PNG post-settle)",
        &png_audit.post_settle_get_bytes,
        &non_preimage_secrets,
    );
    assert_zero_secret_leaks(
        "GET /api/drops/{id} (ZIP post-settle)",
        &zip_audit.post_settle_get_bytes,
        &non_preimage_secrets,
    );
    assert!(
        !png_audit.create_resp_bytes.is_empty() && !zip_audit.create_resp_bytes.is_empty(),
        "expected non-empty POST /api/drops responses"
    );

    // 2. Raw SQLite .db / -wal / -shm bytes BEFORE SqliteDropRepository::connect checkpoints WAL
    for (name, bytes) in read_sqlite_file_family_bytes(&bin.db_path) {
        assert_zero_secret_leaks(name, &bytes, &non_preimage_secrets);
    }

    // Verify SQLite telemetry_counters + queried rows
    let repo = SqliteDropRepository::connect(&bin.db_url)
        .await
        .expect("connect sqlite post-run");
    let counters = repo
        .get_telemetry_counters()
        .await
        .expect("get_telemetry_counters");
    assert_eq!(counters.settled_drops_count, 2);
    assert_eq!(counters.auto_refunds_count, 0);
    assert_eq!(
        counters.cumulative_lsp_fees_base,
        (png_audit.fee_base + zip_audit.fee_base).to_string()
    );
    repo.pool().close().await;

    let rows_bytes = dump_sqlite_rows_bytes(&bin.db_url).await;
    assert_zero_secret_leaks("sqlite_rows_dump", &rows_bytes, &non_preimage_secrets);

    // 3. BlobStore files on disk (including K absence!)
    audit_blobs_dir(&bin.blobs_dir, 2, &blob_and_log_secrets);

    // 4. Captured tracing JSON stdout + stderr logs (must be non-empty and leak-free)
    let stdout_logs = std::fs::read_to_string(&bin.stdout_log_path).expect("read stdout log");
    let stderr_logs = std::fs::read_to_string(&bin.stderr_log_path).expect("read stderr log");
    let combined_logs = format!("{stdout_logs}\n{stderr_logs}");
    assert!(
        !combined_logs.trim().is_empty(),
        "expected non-empty tracing JSON logs from kagidrop-api"
    );
    assert_zero_secret_leaks(
        "kagidrop-api tracing logs",
        combined_logs.as_bytes(),
        &blob_and_log_secrets,
    );
}

#[tokio::test]
async fn mode1_live_binary_guardrails_400_413_422_and_429_semaphore() {
    let tmp = TempDirGuard::new("story33_guardrails");
    let udt = default_test_udt_script();
    let trio = MockFiberTrio::spawn(udt.clone()).await;

    let entered_invoice = Arc::new(Notify::new());
    let proceed_invoice = Arc::new(Notify::new());
    trio.state
        .lock()
        .expect("trio lock")
        .set_new_invoice_gate(Arc::clone(&entered_invoice), Arc::clone(&proceed_invoice));

    let mut bin = LiveBinaryHandle::spawn(
        tmp.path(),
        &trio.buyer_url,
        &trio.lsp_url,
        &trio.seller_url,
        &udt,
        &[("MAX_UPLOAD_BYTES", "1048576")],
    )
    .await;

    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("http client");

    // 0. GET /api/config DTO parity check
    let cfg_resp = http
        .get(format!("{}/api/config", bin.base_url))
        .send()
        .await
        .expect("GET /api/config");
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_json: Value = cfg_resp.json().await.expect("config JSON");
    assert_eq!(cfg_json["max_upload_bytes"], 1_048_576);
    assert_eq!(cfg_json["network_currency"], "Fibt");
    assert_eq!(cfg_json["can_reissue_enabled"], false);

    let valid_png = make_hd_png_with_sentinel("GUARDRAIL_OK");

    // 1. 400 INVALID_UDT_PRICE & missing multipart field / extension mismatch
    for bad_price in ["0", "999999", "100000000001", "not-a-number"] {
        let resp = post_drop_http(&http, &bin.base_url, bad_price, "ok.png", &valid_png).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "price '{bad_price}' must return 400"
        );
        let body: Value = resp.json().await.expect("400 JSON");
        assert_eq!(body["error"]["code"], "INVALID_UDT_PRICE");
        assert!(
            !body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
        );
    }
    let ext_mismatch_resp =
        post_drop_http(&http, &bin.base_url, "1000000", "spoofed.jpg", &valid_png).await;
    assert_eq!(ext_mismatch_resp.status(), StatusCode::BAD_REQUEST);
    let ext_mismatch_body: Value = ext_mismatch_resp.json().await.expect("ext mismatch JSON");
    assert_eq!(ext_mismatch_body["error"]["code"], "INVALID_INPUT");

    let missing_file_body = build_multipart_body(
        "----KagiDropMissingFileBoundary",
        vec![("net_udt_base", None, b"1000000")],
    );
    let missing_file_resp = http
        .post(format!("{}/api/drops", bin.base_url))
        .header(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=----KagiDropMissingFileBoundary",
        )
        .body(missing_file_body)
        .send()
        .await
        .expect("missing file request");
    assert_eq!(missing_file_resp.status(), StatusCode::BAD_REQUEST);
    let missing_file_json: Value = missing_file_resp.json().await.expect("missing file JSON");
    assert_eq!(missing_file_json["error"]["code"], "INVALID_INPUT");

    // 2. 413 PAYLOAD_TOO_LARGE (> MAX_UPLOAD_BYTES = 1_048_576)
    let oversized_payload = vec![0x41u8; 1_048_577];
    let resp_413 = post_drop_http(
        &http,
        &bin.base_url,
        "1000000",
        "oversized.zip",
        &oversized_payload,
    )
    .await;
    assert_eq!(resp_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body_413: Value = resp_413.json().await.expect("413 JSON");
    assert_eq!(body_413["error"]["code"], "PAYLOAD_TOO_LARGE");

    // 3. 422 ANTI_BOMB_REJECTED: ZIP bombs & image bombs
    let ratio_bomb = make_ratio_zip_bomb();
    let count_bomb = make_entry_count_zip_bomb(5_001);
    let encrypted_zip = make_encrypted_flag_zip();
    let corrupt_zip = b"PK\x03\x04corrupt_zip_payload_not_valid".to_vec();
    let dim_bomb_png = make_oversized_dim_png_header(12_001, 12_001);
    let mp_bomb_png = make_oversized_dim_png_header(10_001, 10_001);
    let spoofed_png = b"NOT_A_PNG_MAGIC_BYTES_SPOOF".to_vec();

    for (fname, payload) in [
        ("ratio_bomb.zip", ratio_bomb),
        ("count_bomb.zip", count_bomb),
        ("encrypted.zip", encrypted_zip),
        ("corrupt.zip", corrupt_zip),
        ("huge_dim.png", dim_bomb_png),
        ("over_100mp.png", mp_bomb_png),
        ("spoofed.png", spoofed_png),
    ] {
        let resp = post_drop_http(&http, &bin.base_url, "1000000", fname, &payload).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "bomb '{fname}' must return 422"
        );
        let body: Value = resp.json().await.expect("422 JSON");
        assert_eq!(
            body["error"]["code"], "ANTI_BOMB_REJECTED",
            "bomb '{fname}' body: {body}"
        );
    }

    // 4. 429 WORKER_BUSY + Retry-After: 5 on 1-slot semaphore saturation
    let http_clone = http.clone();
    let base_url_clone = bin.base_url.clone();
    let png_clone = valid_png.clone();
    let first_task = tokio::spawn(async move {
        post_drop_http(&http_clone, &base_url_clone, "5000000", "slot1.png", &png_clone).await
    });

    tokio::time::timeout(Duration::from_secs(5), entered_invoice.notified())
        .await
        .expect("first upload entered new_invoice gate within 5s");

    let resp_429 = post_drop_http(&http, &bin.base_url, "5000000", "slot2.png", &valid_png).await;
    assert_eq!(resp_429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        resp_429
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
    let body_429: Value = resp_429.json().await.expect("429 JSON");
    assert_eq!(body_429["error"]["code"], "WORKER_BUSY");
    assert_eq!(body_429["error"]["retry_after_secs"], 5);

    proceed_invoice.notify_one();
    let resp_1 = first_task.await.expect("first upload task");
    assert_eq!(resp_1.status(), StatusCode::CREATED);

    // Clear gate and verify semaphore released cleanly for subsequent uploads.
    trio.state.lock().expect("trio lock").clear_new_invoice_gate();
    let resp_3 = post_drop_http(&http, &bin.base_url, "5000000", "slot3.png", &valid_png).await;
    assert_eq!(resp_3.status(), StatusCode::CREATED);

    bin.stop();
}

#[tokio::test]
async fn mode1_live_binary_tlc_cutoff_safety_cancel_invoice_and_full_refund() {
    let tmp = TempDirGuard::new("story33_cutoff");
    let udt = default_test_udt_script();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let fnn_client = trio.client(udt.clone());

    // Configure tlc_expiry_unix = now + 10 while SETTLE_SAFETY_MARGIN_SECS = 20 (< DEFAULT_INVOICE_EXPIRY_SECS = 30)
    // so now_unix + SETTLE_SAFETY_MARGIN_SECS >= effective_cutoff_unix triggers cancel_invoice (`AD-8`).
    trio.state
        .lock()
        .expect("trio lock")
        .set_tlc_expiry_offset_secs(10);

    let mut bin = LiveBinaryHandle::spawn(
        tmp.path(),
        &trio.buyer_url,
        &trio.lsp_url,
        &trio.seller_url,
        &udt,
        &[
            ("DEFAULT_INVOICE_EXPIRY_SECS", "30"),
            ("SETTLE_SAFETY_MARGIN_SECS", "20"),
        ],
    )
    .await;

    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("http client");
    let pre_snap =
        snapshot_trio_balances(&http, &fnn_client, &trio.buyer_url, &trio.lsp_url, &trio.seller_url, &udt)
            .await;

    let zip_payload = make_zip_with_sentinel_and_dir(CUTOFF_SECRET_SENTINEL);
    let create_resp = post_drop_http(
        &http,
        &bin.base_url,
        "15000000",
        "cutoff-check.zip",
        &zip_payload,
    )
    .await;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: Value = create_resp.json().await.expect("create JSON");
    let drop_id = created["drop_id"].as_str().expect("drop_id").to_string();
    let salt_b64url = created["salt_b64url"]
        .as_str()
        .expect("salt_b64url")
        .to_string();
    let seller_token = created["seller_token"]
        .as_str()
        .expect("seller_token")
        .to_string();

    let mut sse_resp = http
        .get(format!("{}/api/drops/{drop_id}/events", bin.base_url))
        .send()
        .await
        .expect("SSE connect");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_buf = Vec::new();
    let init_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(1))
        .await
        .expect("Pending SSE");
    assert_eq!(init_ev["status"], "Pending");

    let pay_resp = http
        .post(format!("{}/api/drops/{drop_id}/demo-pay", bin.base_url))
        .body("{}")
        .send()
        .await
        .expect("POST demo-pay");
    assert_eq!(pay_resp.status(), StatusCode::ACCEPTED);

    let cutoff_start = Instant::now();
    let held_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .expect("Held SSE");
    assert_eq!(held_ev["status"], "Held");
    assert_eq!(held_ev["preimage_hex"], Value::Null);

    let cancelled_ev = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
        .await
        .expect("Cancelled SSE within <= 3s");
    assert!(
        cutoff_start.elapsed() <= Duration::from_secs(3),
        "cutoff cancel took > 3s"
    );
    assert_eq!(cancelled_ev["status"], "Cancelled");
    assert_eq!(cancelled_ev["preimage_hex"], Value::Null);

    {
        let g = trio.state.lock().expect("trio lock");
        assert!(
            g.captured_settle.is_empty(),
            "settle_invoice must NOT be called inside safety cutoff"
        );
        assert_eq!(
            g.captured_cancel.len(),
            1,
            "cancel_invoice must be called once on safety cutoff"
        );
    }

    let post_meta_resp = http
        .get(format!("{}/api/drops/{drop_id}", bin.base_url))
        .send()
        .await
        .expect("GET post-cutoff drop");
    assert_eq!(post_meta_resp.status(), StatusCode::OK);
    let post_meta_bytes = post_meta_resp.bytes().await.expect("post-cutoff bytes").to_vec();
    let post_meta: Value = serde_json::from_slice(&post_meta_bytes).expect("post-cutoff JSON");
    assert_eq!(post_meta["status"], "Cancelled");
    assert_eq!(post_meta["settled_preimage_hex"], Value::Null);

    // 100% of locked UDT restored to Buyer, 0 fee deducted.
    let post_snap =
        snapshot_trio_balances(&http, &fnn_client, &trio.buyer_url, &trio.lsp_url, &trio.seller_url, &udt)
            .await;
    assert_eq!(
        post_snap, pre_snap,
        "100% of locked UDT must be restored to Buyer with 0 LSP fee"
    );

    bin.stop();

    let salt_raw = decode_salt_b64url(&salt_b64url).expect("salt raw");
    let secrets = vec![
        TrackedSecret::new("cutoff:plaintext_sentinel", CUTOFF_SECRET_SENTINEL.as_bytes()),
        TrackedSecret::new("cutoff:salt_raw", salt_raw.to_vec()),
        TrackedSecret::new("cutoff:salt_b64url", salt_b64url.as_bytes()),
        TrackedSecret::new("cutoff:seller_token", seller_token.as_bytes()),
    ];
    assert_zero_secret_leaks("GET /api/drops/{id} (Cancelled)", &post_meta_bytes, &secrets);
    for (name, bytes) in read_sqlite_file_family_bytes(&bin.db_path) {
        assert_zero_secret_leaks(name, &bytes, &secrets);
    }

    let repo = SqliteDropRepository::connect(&bin.db_url)
        .await
        .expect("connect sqlite");
    let counters = repo
        .get_telemetry_counters()
        .await
        .expect("telemetry counters");
    assert_eq!(counters.auto_refunds_count, 1);
    assert_eq!(counters.settled_drops_count, 0);
    assert_eq!(counters.cumulative_lsp_fees_base, "0");
    repo.pool().close().await;

    let rows_bytes = dump_sqlite_rows_bytes(&bin.db_url).await;
    assert_zero_secret_leaks("sqlite_rows_dump", &rows_bytes, &secrets);
    audit_blobs_dir(&bin.blobs_dir, 1, &secrets);

    let combined_logs = format!(
        "{}\n{}",
        std::fs::read_to_string(&bin.stdout_log_path).expect("stdout"),
        std::fs::read_to_string(&bin.stderr_log_path).expect("stderr")
    );
    assert!(!combined_logs.trim().is_empty());
    assert_zero_secret_leaks("cutoff tracing logs", combined_logs.as_bytes(), &secrets);
}

// =============================================================================
// Unrevealed `K` & `K_aes` Vault-Spy Zero-Retention Audit + BLK-2 TTL Purge
// =============================================================================

struct SpyPreimageVault {
    inner: RamPreimageVault,
    captured: Arc<Mutex<HashMap<DropId, Zeroizing<[u8; 32]>>>>,
}

impl SpyPreimageVault {
    fn new() -> Self {
        Self {
            inner: RamPreimageVault::new(),
            captured: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl PreimageVault for SpyPreimageVault {
    async fn insert(&self, drop_id: &DropId, preimage: Zeroizing<[u8; 32]>) {
        self.captured
            .lock()
            .expect("spy vault lock")
            .insert(drop_id.clone(), preimage.clone());
        self.inner.insert(drop_id, preimage).await;
    }

    async fn get(&self, drop_id: &DropId) -> Option<Zeroizing<[u8; 32]>> {
        self.inner.get(drop_id).await
    }

    async fn remove(&self, drop_id: &DropId) {
        self.inner.remove(drop_id).await;
    }

    async fn set_withhold_settle(&self, drop_id: &DropId, withhold: bool) {
        self.inner.set_withhold_settle(drop_id, withhold).await;
    }

    async fn is_withhold_settle(&self, drop_id: &DropId) -> bool {
        self.inner.is_withhold_settle(drop_id).await
    }
}

#[tokio::test]
async fn mode1_unrevealed_preimage_zero_retention_and_ttl_expiry_purge() {
    // Part A: Capture exact unrevealed `K` values from active `Pending`, active `Held` (withheld settle),
    // and cutoff-`Cancelled` drops and verify 0 occurrences across all 5 encodings in SQLite, blobs/,
    // HTTP, and multi-thread tracing JSON logs (including `spawn_blocking`).
    {
        let tmp = TempDirGuard::new("story33_unrevealed_k");
        let udt = default_test_udt_script();
        let trio = MockFiberTrio::spawn(udt.clone()).await;
        trio.state
            .lock()
            .expect("trio lock")
            .set_tlc_expiry_offset_secs(10);

        let cfg = build_test_config(
            tmp.path(),
            &trio.buyer_url,
            &trio.lsp_url,
            &trio.seller_url,
            &udt,
            &[
                ("DEFAULT_INVOICE_EXPIRY_SECS", "30"),
                ("SETTLE_SAFETY_MARGIN_SECS", "20"),
            ],
        );

        let log_capture = ScopedGlobalLogCapture::install();

        let repo = Arc::new(
            SqliteDropRepository::connect(&cfg.database_url)
                .await
                .expect("sqlite connect"),
        );
        let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
        local_store.ensure_root_dir().await.expect("blobs dir");
        let spy_vault = Arc::new(SpyPreimageVault::new());
        let vault_dyn: Arc<dyn PreimageVault> = spy_vault.clone();
        let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
        let coordinator = Arc::new(DropStateCoordinator::new(
            repo.clone(),
            vault_dyn.clone(),
            false,
        ));
        let drop_service = Arc::new(DropService::new_with_coordinator(
            Arc::clone(&cfg),
            local_store.clone(),
            repo.clone(),
            gw.clone(),
            vault_dyn.clone(),
            Arc::clone(&coordinator),
        ));
        let watcher = SettlementWatcher::new(
            Arc::clone(&cfg),
            repo.clone(),
            gw,
            vault_dyn.clone(),
            coordinator,
        );
        let app = build_router_with_drop_service(cfg, local_store, repo.clone(), drop_service);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind in-process server");
        let addr = listener.local_addr().expect("addr");
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("http client");
        let base_url = format!("http://{addr}");
        let zip_payload = make_zip_with_sentinel_and_dir(VAULT_SECRET_SENTINEL);

        // Drop 1 stays Pending (unrevealed K in volatile RAM)
        let r1 = post_drop_http(&http, &base_url, "10000000", "pending.zip", &zip_payload).await;
        assert_eq!(r1.status(), StatusCode::CREATED);
        let c1: Value = r1.json().await.expect("drop1 JSON");
        let id1 = DropId::parse(c1["drop_id"].as_str().expect("id1")).expect("DropId1");
        let salt1 = c1["salt_b64url"].as_str().expect("salt1").to_string();
        let tok1 = c1["seller_token"].as_str().expect("tok1").to_string();

        // Drop 2 goes through demo-pay -> deterministic 409 ALREADY_INFLIGHT -> Received -> cutoff cancel_invoice
        let r2 = post_drop_http(&http, &base_url, "10000000", "cutoff.zip", &zip_payload).await;
        assert_eq!(r2.status(), StatusCode::CREATED);
        let c2: Value = r2.json().await.expect("drop2 JSON");
        let id2 = DropId::parse(c2["drop_id"].as_str().expect("id2")).expect("DropId2");
        let salt2 = c2["salt_b64url"].as_str().expect("salt2").to_string();
        let tok2 = c2["seller_token"].as_str().expect("tok2").to_string();

        let pay2 = http
            .post(format!("{base_url}/api/drops/{id2}/demo-pay"))
            .body("{}")
            .send()
            .await
            .expect("demo-pay2");
        assert_eq!(pay2.status(), StatusCode::ACCEPTED);

        // Deterministic ALREADY_INFLIGHT check before watcher ticks
        let pay2_dup = http
            .post(format!("{base_url}/api/drops/{id2}/demo-pay"))
            .body("{}")
            .send()
            .await
            .expect("demo-pay2 duplicate");
        assert_eq!(pay2_dup.status(), StatusCode::CONFLICT);
        let pay2_dup_json: Value = pay2_dup.json().await.expect("dup JSON");
        assert_eq!(pay2_dup_json["error"]["code"], "ALREADY_INFLIGHT");

        // Drop 3 goes through demo-pay -> Received -> Held (withhold_settle keeps unrevealed K in RAM)
        let r3 = post_drop_http(&http, &base_url, "10000000", "held.zip", &zip_payload).await;
        assert_eq!(r3.status(), StatusCode::CREATED);
        let c3: Value = r3.json().await.expect("drop3 JSON");
        let id3 = DropId::parse(c3["drop_id"].as_str().expect("id3")).expect("DropId3");
        let salt3 = c3["salt_b64url"].as_str().expect("salt3").to_string();
        let tok3 = c3["seller_token"].as_str().expect("tok3").to_string();
        vault_dyn.set_withhold_settle(&id3, true).await;

        let pay3 = http
            .post(format!("{base_url}/api/drops/{id3}/demo-pay"))
            .body("{}")
            .send()
            .await
            .expect("demo-pay3");
        assert_eq!(pay3.status(), StatusCode::ACCEPTED);

        watcher
            .tick_once(current_unix_secs())
            .await
            .expect("watcher cutoff + held tick");
        assert!(
            vault_dyn.get(&id2).await.is_none(),
            "cutoff-cancelled drop K must be purged from PreimageVault"
        );
        assert!(
            vault_dyn.get(&id1).await.is_some(),
            "Pending drop K must remain in volatile RAM vault"
        );
        assert!(
            vault_dyn.get(&id3).await.is_some(),
            "Held drop K must remain in volatile RAM vault"
        );

        let get1_bytes = http
            .get(format!("{base_url}/api/drops/{id1}"))
            .send()
            .await
            .expect("GET id1")
            .bytes()
            .await
            .expect("bytes1")
            .to_vec();
        let get2_bytes = http
            .get(format!("{base_url}/api/drops/{id2}"))
            .send()
            .await
            .expect("GET id2")
            .bytes()
            .await
            .expect("bytes2")
            .to_vec();
        let get3_bytes = http
            .get(format!("{base_url}/api/drops/{id3}"))
            .send()
            .await
            .expect("GET id3")
            .bytes()
            .await
            .expect("bytes3")
            .to_vec();
        let get3_json: Value = serde_json::from_slice(&get3_bytes).expect("get3 JSON");
        assert_eq!(get3_json["status"], "Held");
        assert_eq!(get3_json["settled_preimage_hex"], Value::Null);

        srv_handle.abort();

        let captured = spy_vault.captured.lock().expect("spy lock").clone();
        let k1 = captured.get(&id1).expect("captured k1");
        let k2 = captured.get(&id2).expect("captured k2");
        let k3 = captured.get(&id3).expect("captured k3");
        let s1_raw = decode_salt_b64url(&salt1).expect("s1");
        let s2_raw = decode_salt_b64url(&salt2).expect("s2");
        let s3_raw = decode_salt_b64url(&salt3).expect("s3");
        let kaes1 = kagidrop_api::domain::crypto::derive_aes_key(k1, &s1_raw).expect("kaes1");
        let kaes2 = kagidrop_api::domain::crypto::derive_aes_key(k2, &s2_raw).expect("kaes2");
        let kaes3 = kagidrop_api::domain::crypto::derive_aes_key(k3, &s3_raw).expect("kaes3");

        let secrets = vec![
            TrackedSecret::new("vault:sentinel", VAULT_SECRET_SENTINEL.as_bytes()),
            TrackedSecret::new("pending:unrevealed_k", k1.to_vec()),
            TrackedSecret::new("pending:k_aes", kaes1.to_vec()),
            TrackedSecret::new("pending:salt_raw", s1_raw.to_vec()),
            TrackedSecret::new("pending:salt_b64url", salt1.as_bytes()),
            TrackedSecret::new("pending:seller_token", tok1.as_bytes()),
            TrackedSecret::new("cancelled:unrevealed_k", k2.to_vec()),
            TrackedSecret::new("cancelled:k_aes", kaes2.to_vec()),
            TrackedSecret::new("cancelled:salt_raw", s2_raw.to_vec()),
            TrackedSecret::new("cancelled:salt_b64url", salt2.as_bytes()),
            TrackedSecret::new("cancelled:seller_token", tok2.as_bytes()),
            TrackedSecret::new("held:unrevealed_k", k3.to_vec()),
            TrackedSecret::new("held:k_aes", kaes3.to_vec()),
            TrackedSecret::new("held:salt_raw", s3_raw.to_vec()),
            TrackedSecret::new("held:salt_b64url", salt3.as_bytes()),
            TrackedSecret::new("held:seller_token", tok3.as_bytes()),
        ];

        assert_zero_secret_leaks("GET /api/drops/{id1} (Pending)", &get1_bytes, &secrets);
        assert_zero_secret_leaks("GET /api/drops/{id2} (Cancelled)", &get2_bytes, &secrets);
        assert_zero_secret_leaks("GET /api/drops/{id3} (Held)", &get3_bytes, &secrets);

        let db_path = tmp.path().join("kagidrop.db");
        let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));

        // Scan raw .db / -wal / -shm BEFORE repo.pool().close() checkpoints and removes WAL.
        for (name, bytes) in read_sqlite_file_family_bytes(&db_path) {
            assert_zero_secret_leaks(name, &bytes, &secrets);
        }
        repo.pool().close().await;

        let rows_bytes = dump_sqlite_rows_bytes(&db_url).await;
        assert_zero_secret_leaks("sqlite_rows_dump", &rows_bytes, &secrets);
        audit_blobs_dir(&tmp.path().join("blobs"), 3, &secrets);

        let logs = log_capture.take_string();
        assert!(!logs.trim().is_empty(), "tracing JSON logs must be non-empty");
        assert!(
            logs.contains("settlement_watcher skipping settle/cancel due to volatile withhold_settle"),
            "expected multi-thread watcher log line in global tracing capture: {logs}"
        );
        assert_zero_secret_leaks("in-process tracing logs", logs.as_bytes(), &secrets);
    }

    // Part B: BLK-2 BLOB_TTL_SECS=4 live binary TTL purge (`GET /api/drops/{id}` & sibling routes -> 404,
    // `drops` row + local blobs deleted, `telemetry_counters` preserved, zero-retention scan).
    {
        let tmp = TempDirGuard::new("story33_ttl_purge");
        let udt = default_test_udt_script();
        let trio = MockFiberTrio::spawn(udt.clone()).await;
        let mut bin = LiveBinaryHandle::spawn(
            tmp.path(),
            &trio.buyer_url,
            &trio.lsp_url,
            &trio.seller_url,
            &udt,
            &[("BLOB_TTL_SECS", "4")],
        )
        .await;

        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("http client");
        let net_udt = 20_000_000u64;
        let expected_fee = expected_fee_base(net_udt);
        let zip_payload = make_zip_with_sentinel_and_dir(TTL_SECRET_SENTINEL);

        let create_resp = post_drop_http(
            &http,
            &bin.base_url,
            &net_udt.to_string(),
            "ttl-purge.zip",
            &zip_payload,
        )
        .await;
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created: Value = create_resp.json().await.expect("create JSON");
        let drop_id = created["drop_id"].as_str().expect("drop_id").to_string();
        let salt_b64url = created["salt_b64url"].as_str().expect("salt_b64url").to_string();
        let seller_token = created["seller_token"].as_str().expect("seller_token").to_string();

        let mut sse_resp = http
            .get(format!("{}/api/drops/{drop_id}/events", bin.base_url))
            .send()
            .await
            .expect("SSE");
        let mut sse_buf = Vec::new();
        let _ = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(1))
            .await
            .expect("Pending");

        let pay_resp = http
            .post(format!("{}/api/drops/{drop_id}/demo-pay", bin.base_url))
            .body("{}")
            .send()
            .await
            .expect("demo-pay");
        assert_eq!(pay_resp.status(), StatusCode::ACCEPTED);

        let mut preimage_hex = None;
        for _ in 0..4 {
            if let Some(ev) = next_status_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2)).await
                && ev["status"] == "Settled"
            {
                preimage_hex = ev["preimage_hex"].as_str().map(str::to_string);
                break;
            }
        }
        let preimage_hex = preimage_hex.expect("drop must reach Settled before TTL expiry");
        drop(sse_resp);

        // Wait past BLOB_TTL_SECS=4 for GET /api/drops/{id} -> 404 AND background TtlSweeper deletion.
        let mut expired_404 = false;
        let mut blobs_empty = false;
        let deadline = Instant::now() + Duration::from_secs(9);
        while Instant::now() < deadline {
            let resp = http
                .get(format!("{}/api/drops/{drop_id}", bin.base_url))
                .send()
                .await
                .expect("GET drop after TTL");
            if resp.status() == StatusCode::NOT_FOUND {
                expired_404 = true;
            }
            let mut blob_files = Vec::new();
            collect_files_recursive(&bin.blobs_dir, &mut blob_files);
            if blob_files.is_empty() {
                blobs_empty = true;
            }
            if expired_404 && blobs_empty {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        assert!(expired_404, "GET /api/drops/{drop_id} must return 404 after BLOB_TTL_SECS");
        assert!(blobs_empty, "TtlSweeper must purge local blobs after BLOB_TTL_SECS");

        // Verify all sibling endpoints return 404 post-TTL
        for url in [
            format!("{}/api/drops/{drop_id}/preview", bin.base_url),
            format!("{}/api/drops/{drop_id}/ciphertext", bin.base_url),
            format!("{}/api/drops/{drop_id}/events", bin.base_url),
        ] {
            let r = http.get(&url).send().await.expect("GET sibling post-TTL");
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "{url} must return 404 post-TTL");
        }
        let post_ttl_pay = http
            .post(format!("{}/api/drops/{drop_id}/demo-pay", bin.base_url))
            .body("{}")
            .send()
            .await
            .expect("POST demo-pay post-TTL");
        assert_eq!(post_ttl_pay.status(), StatusCode::NOT_FOUND);

        bin.stop();

        let salt_raw = decode_salt_b64url(&salt_b64url).expect("salt raw");
        let k_raw = hex::decode(&preimage_hex).expect("k raw");
        let non_preimage_secrets = vec![
            TrackedSecret::new("ttl:sentinel", TTL_SECRET_SENTINEL.as_bytes()),
            TrackedSecret::new("ttl:salt_raw", salt_raw.to_vec()),
            TrackedSecret::new("ttl:salt_b64url", salt_b64url.as_bytes()),
            TrackedSecret::new("ttl:seller_token", seller_token.as_bytes()),
        ];
        let log_secrets = vec![
            TrackedSecret::new("ttl:sentinel", TTL_SECRET_SENTINEL.as_bytes()),
            TrackedSecret::new("ttl:salt_raw", salt_raw.to_vec()),
            TrackedSecret::new("ttl:salt_b64url", salt_b64url.as_bytes()),
            TrackedSecret::new("ttl:seller_token", seller_token.as_bytes()),
            TrackedSecret::new("ttl:preimage_k", k_raw),
        ];

        for (name, bytes) in read_sqlite_file_family_bytes(&bin.db_path) {
            assert_zero_secret_leaks(name, &bytes, &non_preimage_secrets);
        }

        let repo = SqliteDropRepository::connect(&bin.db_url)
            .await
            .expect("sqlite connect");
        assert!(
            repo.list_recent_drops(10)
                .await
                .expect("list drops")
                .is_empty(),
            "TtlSweeper must delete expired row from drops table"
        );
        let counters = repo
            .get_telemetry_counters()
            .await
            .expect("telemetry counters");
        assert_eq!(counters.settled_drops_count, 1);
        assert_eq!(counters.cumulative_lsp_fees_base, expected_fee.to_string());
        repo.pool().close().await;

        let rows_bytes = dump_sqlite_rows_bytes(&bin.db_url).await;
        assert_zero_secret_leaks("ttl_sqlite_rows_dump", &rows_bytes, &non_preimage_secrets);

        let combined_logs = format!(
            "{}\n{}",
            std::fs::read_to_string(&bin.stdout_log_path).expect("stdout"),
            std::fs::read_to_string(&bin.stderr_log_path).expect("stderr")
        );
        assert!(!combined_logs.trim().is_empty());
        assert_zero_secret_leaks("ttl tracing logs", combined_logs.as_bytes(), &log_secrets);
    }
}

#[tokio::test]
async fn mode1_large_payload_attestation_peak_rss_under_2_5gb() {
    let tmp = TempDirGuard::new("story33_large_rss");
    let udt = default_test_udt_script();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let cfg = build_test_config(
        tmp.path(),
        &trio.buyer_url,
        &trio.lsp_url,
        &trio.seller_url,
        &udt,
        &[],
    );

    let repo = Arc::new(
        SqliteDropRepository::connect(&cfg.database_url)
            .await
            .expect("sqlite connect"),
    );
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.expect("blobs dir");
    let vault = Arc::new(RamPreimageVault::new());
    let gw = Arc::new(trio.client(udt));

    let app = build_router_with_services(cfg, local_store, repo.clone(), gw, vault);

    let payload_mb = std::env::var("KAGIDROP_LARGE_RSS_MB")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .map(|mb| mb.clamp(16, 250))
        .unwrap_or(64);
    let zip_bytes = make_large_stored_zip(payload_mb * 1024 * 1024);
    let expected_len = u64::try_from(zip_bytes.len()).expect("zip len fits u64");

    let pre_rss = measure_peak_rss_bytes();
    let body = build_multipart_body(
        "----KagiDropLargeRssBoundary",
        vec![
            ("net_udt_base", None, b"50000000"),
            ("file", Some("large-bundle.zip"), &zip_bytes),
        ],
    );
    drop(zip_bytes);

    let req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=----KagiDropLargeRssBoundary",
        )
        .body(Body::from(body))
        .expect("build large upload request");

    let resp = app.oneshot(req).await.expect("execute large upload");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read response body");
    let created: Value = serde_json::from_slice(&resp_bytes).expect("parse created JSON");
    assert_eq!(
        created["manifest"]["plaintext_size_bytes"].as_u64(),
        Some(expected_len)
    );

    let post_rss = measure_peak_rss_bytes();
    const MAX_PEAK_RSS_BYTES: u64 = 2_500_000_000;
    assert!(
        post_rss <= MAX_PEAK_RSS_BYTES,
        "peak RSS {post_rss} bytes exceeded 2.5 GB ceiling ({MAX_PEAK_RSS_BYTES} bytes)"
    );
    let delta_rss = post_rss.saturating_sub(pre_rss);
    let max_expected_delta = u64::try_from(payload_mb).expect("mb") * 4 * 1024 * 1024 + 256 * 1024 * 1024;
    assert!(
        delta_rss <= max_expected_delta,
        "peak RSS delta {delta_rss} bytes suggests excessive buffer amplification for {payload_mb} MiB payload (pre={pre_rss}, post={post_rss})"
    );

    repo.pool().close().await;
}

// =============================================================================
// Mode 2 Test (Opt-In Live 3-Node Docker `nervos/fiber` Trio, `#[ignore]`)
// =============================================================================

#[tokio::test]
#[ignore = "requires live 3-node Docker nervos/fiber trio and KAGIDROP_LIVE_FIBER_E2E=1"]
async fn live_fiber_forge_3_node_e2e_and_zero_retention_audit() {
    if std::env::var("KAGIDROP_LIVE_FIBER_E2E").as_deref() != Ok("1") {
        return;
    }

    let currency = std::env::var("FIBER_NETWORK_CURRENCY").unwrap_or_else(|_| "Fibt".to_string());
    assert_eq!(currency, "Fibt", "Mode 2 live Fiber Forge requires Fibt devnet");

    let buyer_url = std::env::var("FNN_BUYER_RPC_URL").expect("FNN_BUYER_RPC_URL");
    let lsp_url = std::env::var("FNN_LSP_RPC_URL").expect("FNN_LSP_RPC_URL");
    let seller_url = std::env::var("FNN_SELLER_RPC_URL").expect("FNN_SELLER_RPC_URL");
    let udt_json = std::env::var("UDT_TYPE_SCRIPT_JSON").expect("UDT_TYPE_SCRIPT_JSON");
    let udt: UdtTypeScript = serde_json::from_str(&udt_json).expect("valid UDT_TYPE_SCRIPT_JSON");

    let fnn_client = FnnRpcClient::new(
        buyer_url.clone(),
        lsp_url.clone(),
        seller_url.clone(),
        currency,
        udt.clone(),
    )
    .expect("FnnRpcClient");
    let health = fnn_client.node_health().await;
    assert_eq!(health.len(), 3);
    for node in &health {
        assert!(node.online, "live Fiber node {} must be online", node.name);
        assert!(
            !node.channels.is_empty(),
            "live Fiber node {} must have a ChannelReady UDT channel",
            node.name
        );
    }

    let tmp = TempDirGuard::new("story33_live_fiber_forge");
    let mut bin = LiveBinaryHandle::spawn(
        tmp.path(),
        &buyer_url,
        &lsp_url,
        &seller_url,
        &udt,
        &[("STORAGE_BACKEND", "local")],
    )
    .await;

    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("http client");

    let png_spec = DeliverableSpec {
        label: "LIVE_HD_PNG",
        filename: "live-artwork.png",
        payload: make_hd_png_with_sentinel(PNG_SECRET_SENTINEL),
        sentinel: PNG_SECRET_SENTINEL,
        net_udt_base: 25_000_000,
        expected_preview_ct: "image/png",
    };
    let zip_spec = DeliverableSpec {
        label: "LIVE_ZIP_ARCHIVE",
        filename: "live-bundle.zip",
        payload: make_zip_with_sentinel_and_dir(ZIP_SECRET_SENTINEL),
        sentinel: ZIP_SECRET_SENTINEL,
        net_udt_base: 40_000_000,
        expected_preview_ct: "application/json",
    };

    let endpoints = TrioEndpoints {
        buyer_url: &buyer_url,
        lsp_url: &lsp_url,
        seller_url: &seller_url,
        udt: &udt,
    };
    let png_audit = run_full_e2e_deliverable(
        &http,
        &fnn_client,
        &bin.base_url,
        &endpoints,
        &png_spec,
        true,
    )
    .await;
    let zip_audit = run_full_e2e_deliverable(
        &http,
        &fnn_client,
        &bin.base_url,
        &endpoints,
        &zip_spec,
        true,
    )
    .await;

    bin.stop();

    let mut non_preimage_secrets = Vec::new();
    let mut blob_and_log_secrets = Vec::new();
    for audit in [&png_audit, &zip_audit] {
        let salt_raw = decode_salt_b64url(&audit.salt_b64url).expect("salt raw");
        let k_raw = hex::decode(&audit.preimage_hex).expect("k raw");
        for s in [
            TrackedSecret::new(format!("{}:plaintext_sentinel", audit.drop_id), audit.sentinel.as_bytes().to_vec()),
            TrackedSecret::new(format!("{}:salt_raw", audit.drop_id), salt_raw.to_vec()),
            TrackedSecret::new(format!("{}:salt_b64url", audit.drop_id), audit.salt_b64url.as_bytes().to_vec()),
            TrackedSecret::new(format!("{}:k_aes", audit.drop_id), audit.k_aes.to_vec()),
            TrackedSecret::new(format!("{}:seller_token", audit.drop_id), audit.seller_token.as_bytes().to_vec()),
        ] {
            non_preimage_secrets.push(TrackedSecret::new(s.label.clone(), s.raw.clone()));
            blob_and_log_secrets.push(s);
        }
        blob_and_log_secrets.push(TrackedSecret::new(
            format!("{}:settled_preimage_k", audit.drop_id),
            k_raw,
        ));
    }

    assert_zero_secret_leaks(
        "live GET /api/drops/{id} (PNG pre-settle)",
        &png_audit.pre_settle_get_bytes,
        &blob_and_log_secrets,
    );
    assert_zero_secret_leaks(
        "live GET /api/drops/{id} (ZIP pre-settle)",
        &zip_audit.pre_settle_get_bytes,
        &blob_and_log_secrets,
    );
    assert_zero_secret_leaks(
        "live GET /api/drops/{id} (PNG post-settle)",
        &png_audit.post_settle_get_bytes,
        &non_preimage_secrets,
    );
    assert_zero_secret_leaks(
        "live GET /api/drops/{id} (ZIP post-settle)",
        &zip_audit.post_settle_get_bytes,
        &non_preimage_secrets,
    );

    for (name, bytes) in read_sqlite_file_family_bytes(&bin.db_path) {
        assert_zero_secret_leaks(name, &bytes, &non_preimage_secrets);
    }

    let repo = SqliteDropRepository::connect(&bin.db_url)
        .await
        .expect("connect sqlite post-run");
    let counters = repo
        .get_telemetry_counters()
        .await
        .expect("get_telemetry_counters");
    assert_eq!(counters.settled_drops_count, 2);
    assert_eq!(counters.auto_refunds_count, 0);
    assert_eq!(
        counters.cumulative_lsp_fees_base,
        (png_audit.fee_base + zip_audit.fee_base).to_string()
    );
    repo.pool().close().await;

    let rows_bytes = dump_sqlite_rows_bytes(&bin.db_url).await;
    assert_zero_secret_leaks("sqlite_rows_dump", &rows_bytes, &non_preimage_secrets);
    audit_blobs_dir(&bin.blobs_dir, 2, &blob_and_log_secrets);

    let combined_logs = format!(
        "{}\n{}",
        std::fs::read_to_string(&bin.stdout_log_path).expect("stdout"),
        std::fs::read_to_string(&bin.stderr_log_path).expect("stderr")
    );
    assert!(!combined_logs.trim().is_empty());
    assert_zero_secret_leaks(
        "live Fiber Forge tracing logs",
        combined_logs.as_bytes(),
        &blob_and_log_secrets,
    );
}
