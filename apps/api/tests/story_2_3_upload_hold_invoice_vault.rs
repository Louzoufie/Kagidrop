use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State as AxumState};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::routing::post;
use axum::{Json, response::IntoResponse};
use ed25519_dalek::SigningKey;
use image::{
    ExtendedColorType, ImageEncoder, RgbaImage,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;
use tower::ServiceExt;
use tracing_subscriber::fmt::{MakeWriter, format::FmtSpan};
use zeroize::Zeroizing;
use zip::write::SimpleFileOptions;

use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::rate_limit::{IpRateLimiter, extract_client_ip};
use kagidrop_api::adapters::http::{
    build_router_with_drop_service, build_router_with_services, build_router_with_storage,
};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::logging::ScrubbingWriter;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{
    AppConfig, ConfigError, EXAMPLE_WORKER_PRIVKEY_HEX, MAX_JS_SAFE_INTEGER,
};
use kagidrop_api::application::drop_service::DropService;
use kagidrop_api::domain::attest::verify_manifest_signature;
use kagidrop_api::domain::crypto::{
    decode_salt_b64url, decrypt_blob_for_verification, sha256_hex, verify_seller_token,
};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    AttestationManifest, DropId, DropRecord, DropStatus, FiberInvoiceStatus, FiberPaymentStatus,
    HoldInvoiceParams, NodeHealth, StoredBlobRef, TelemetryCounters, UdtTypeScript,
};
use kagidrop_api::domain::ports::{
    BlobStore, BlobStream, CounterDelta, DropRepository, FiberGateway, PreimageVault,
};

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

#[derive(Clone)]
struct SharedBufferWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl Write for SharedBufferWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct SharedScrubbingMakeWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl<'a> MakeWriter<'a> for SharedScrubbingMakeWriter {
    type Writer = ScrubbingWriter<SharedBufferWriter>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(SharedBufferWriter {
            buf: Arc::clone(&self.buf),
        })
    }
}

fn derived_pubkey_hex() -> String {
    let mut seed = [0u8; 32];
    hex::decode_to_slice(EXAMPLE_WORKER_PRIVKEY_HEX, &mut seed).unwrap();
    let signing = SigningKey::from_bytes(&seed);
    hex::encode(signing.verifying_key().to_bytes())
}

fn build_test_config(
    temp_dir: &std::path::Path,
    buyer_url: &str,
    lsp_url: &str,
    seller_url: &str,
    overrides: &[(&str, &str)],
) -> Arc<AppConfig> {
    let db_path = temp_dir.join("kagidrop.db");
    let blobs_dir = temp_dir.join("blobs");
    let db_url = format!("sqlite://{}", db_path.display());

    let mut vars = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "test".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            derived_pubkey_hex(),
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
        ("RATE_LIMIT_DROPS_PER_MIN".to_string(), "240".to_string()),
        ("RATE_LIMIT_DROPS_BURST".to_string(), "240".to_string()),
        (
            "UDT_TYPE_SCRIPT_JSON".to_string(),
            r#"{"code_hash":"0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","hash_type":"type","args":"0x1234"}"#.to_string(),
        ),
    ]);
    for (k, v) in overrides {
        vars.insert((*k).to_string(), (*v).to_string());
    }
    Arc::new(AppConfig::from_map(&vars).expect("valid test AppConfig"))
}

fn make_sample_png_bytes() -> Vec<u8> {
    let mut img = RgbaImage::new(32, 24);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 7) as u8, (y * 9) as u8, 200, 255]);
    }
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&img, 32, 24, ExtendedColorType::Rgba8)
        .expect("encode png");
    out
}

fn make_sample_jpeg_bytes() -> Vec<u8> {
    let mut img = image::RgbImage::new(32, 24);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x * 5) as u8, (y * 10) as u8, 120]);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 85)
        .write_image(&img, 32, 24, ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

fn make_sample_webp_bytes() -> Vec<u8> {
    let mut img = RgbaImage::new(32, 24);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 6) as u8, (y * 8) as u8, 180, 255]);
    }
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&img, 32, 24, ExtendedColorType::Rgba8)
        .expect("encode webp");
    out
}

fn make_sample_zip_bytes() -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("notes/secret.txt", opts).unwrap();
    writer
        .write_all(b"KAGIDROP_SECRET_PLAINTEXT_MARKER_998877")
        .unwrap();
    writer.start_file("logos/mark.svg", opts).unwrap();
    writer
        .write_all(b"<svg><rect width='10' height='10'/></svg>")
        .unwrap();
    writer.finish().unwrap().into_inner()
}

fn make_large_stored_zip_bytes(payload_size: usize) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("large-asset.bin", opts).unwrap();
    let mut payload = vec![0u8; payload_size];
    for (idx, byte) in payload.iter_mut().enumerate() {
        *byte = ((idx * 31 + 7) & 0xff) as u8;
    }
    writer.write_all(&payload).unwrap();
    writer.finish().unwrap().into_inner()
}

fn make_zip_bomb_bytes() -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("bomb.txt", opts).unwrap();
    let payload = vec![0u8; 1024 * 1024];
    writer.write_all(&payload).unwrap();
    writer.finish().unwrap().into_inner()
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

fn build_post_drop_request(
    boundary: &str,
    body: Vec<u8>,
    extra_headers: &[(&str, &str)],
) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        );
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    builder.body(Body::from(body)).unwrap()
}

async fn read_body_json(resp: axum::response::Response) -> (StatusCode, HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read response body");
    let json: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
}

fn assert_no_blob_leaks_or_tmp_files(
    blobs_root: &std::path::Path,
    forbidden_strings: &[&str],
    forbidden_raw: &[&[u8]],
) {
    fn walk(
        dir: &std::path::Path,
        forbidden_strings: &[&str],
        forbidden_raw: &[&[u8]],
    ) {
        if !dir.exists() {
            return;
        }
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with(".tmp-"),
                "leftover temp staging file found in blob store: {}",
                path.display()
            );
            if path.is_dir() {
                walk(&path, forbidden_strings, forbidden_raw);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                let lossy = String::from_utf8_lossy(&bytes);
                for s in forbidden_strings {
                    assert!(
                        !lossy.contains(s),
                        "secret string leaked in blob file {}",
                        path.display()
                    );
                }
                for raw in forbidden_raw {
                    assert!(
                        !bytes.windows(raw.len()).any(|w| w == *raw),
                        "raw secret bytes leaked in blob file {}",
                        path.display()
                    );
                }
            }
        }
    }
    walk(blobs_root, forbidden_strings, forbidden_raw);
}

#[derive(Clone, Default)]
struct MockRpcState {
    calls: Arc<Mutex<Vec<Value>>>,
    fail_new_invoice_rpc: Arc<Mutex<Option<(StatusCode, Value)>>>,
    cancel_returns_null_result: Arc<Mutex<bool>>,
    invoice_counter: Arc<Mutex<u64>>,
}

async fn mock_rpc_handler(
    AxumState(state): AxumState<MockRpcState>,
    Json(req): Json<Value>,
) -> (StatusCode, Json<Value>) {
    state.calls.lock().unwrap().push(req.clone());
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned().unwrap_or(json!(1));

    match method {
        "new_invoice" => {
            if let Some((status, body)) = state.fail_new_invoice_rpc.lock().unwrap().clone() {
                return (status, Json(body));
            }
            let mut seq = state.invoice_counter.lock().unwrap();
            *seq += 1;
            let addr = format!("fib1testinvoice{:04}", *seq);
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "invoice_address": addr }
                })),
            )
        }
        "cancel_invoice" => {
            let result = if *state.cancel_returns_null_result.lock().unwrap() {
                Value::Null
            } else {
                json!({})
            };
            (
                StatusCode::OK,
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
            )
        }
        _ => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unhandled method {method}") }
            })),
        ),
    }
}

async fn spawn_mock_rpc_server(
    handler_state: MockRpcState,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/", post(mock_rpc_handler))
        .with_state(handler_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn post_api_drops_png_jpeg_webp_zip_zero_retention_logs_and_roundtrip_decrypt() {
    let temp = TempDirGuard::new("story23_happy");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    // Default expiry (86400s -> "0x15180") verified on PNG/JPEG/WebP/ZIP.
    let config = build_test_config(temp.path(), &seller_url, &seller_url, &seller_url, &[]);
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    let app = build_router_with_services(
        Arc::clone(&config),
        local_store.clone(),
        repo.clone(),
        gateway,
        vault.clone(),
    );

    let png_bytes = make_sample_png_bytes();
    let jpeg_bytes = make_sample_jpeg_bytes();
    let webp_bytes = make_sample_webp_bytes();
    let zip_bytes = make_sample_zip_bytes();

    static GLOBAL_TRACING_INIT: std::sync::Once = std::sync::Once::new();
    GLOBAL_TRACING_INIT.call_once(|| {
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
        let _ = tracing::subscriber::set_global_default(AlwaysEnabledNoopSubscriber);
    });

    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(FmtSpan::CLOSE)
        .with_current_span(false)
        .with_writer(SharedScrubbingMakeWriter {
            buf: Arc::clone(&log_buf),
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let mut captured_secrets: Vec<(String, String, Vec<u8>, Vec<u8>)> = Vec::new();

    for (label, fname, raw_bytes, net_price_str, expected_fee, expected_total, expected_ct) in [
        (
            "png",
            "hero-render.png",
            png_bytes.as_slice(),
            "10000000",
            "150000",
            "10150000",
            "image/png",
        ),
        (
            "jpeg",
            "photo-pack.jpg",
            jpeg_bytes.as_slice(),
            "1000000",
            "15000",
            "1015000",
            "image/jpeg",
        ),
        (
            "webp",
            "vector-art.webp",
            webp_bytes.as_slice(),
            "5000000",
            "75000",
            "5075000",
            "image/webp",
        ),
        (
            "zip",
            "brand-pack.zip",
            zip_bytes.as_slice(),
            "250000000",
            "3750000",
            "253750000",
            "application/json",
        ),
    ] {
        let boundary = format!("----kagiboundary-{label}");
        let body = build_multipart_body(
            &boundary,
            vec![
                ("net_udt_base", None, net_price_str.as_bytes()),
                ("file", Some(fname), raw_bytes),
            ],
        );
        let req = build_post_drop_request(&boundary, body, &[]);
        let resp = app.clone().oneshot(req).await.unwrap();
        let (status, headers, json) = read_body_json(resp).await;

        assert_eq!(status, StatusCode::CREATED, "label={label}: {json}");
        assert_eq!(
            headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), 6, "exact 6 response keys required: {json}");
        let drop_id_str = obj["drop_id"].as_str().unwrap();
        let drop_id = DropId::parse(drop_id_str).unwrap();
        let hold_invoice = obj["hold_invoice"].as_str().unwrap();
        let seller_token = obj["seller_token"].as_str().unwrap();
        let salt_b64url = obj["salt_b64url"].as_str().unwrap();
        let expires_at = obj["expires_at"].as_i64().unwrap();
        let manifest: AttestationManifest =
            serde_json::from_value(obj["manifest"].clone()).unwrap();

        assert!(hold_invoice.starts_with("fib1testinvoice"));
        assert_eq!(salt_b64url.len(), 22);
        let salt_bytes = decode_salt_b64url(salt_b64url).unwrap();
        verify_manifest_signature(&manifest, &config.expected_worker_pubkey_ed25519).unwrap();
        assert_eq!(manifest.expiry_unix, expires_at);

        let k_bytes = vault.get(&drop_id).await.expect("vault must hold K");
        let k_hex = hex::encode(*k_bytes);
        assert_eq!(sha256_hex(&*k_bytes), manifest.payment_hash);

        let record = repo.get_drop(&drop_id).await.unwrap().expect("DB row");
        assert_eq!(record.status, DropStatus::Pending);
        assert_eq!(record.settled_preimage_hex, None);
        assert_eq!(record.net_udt_base, net_price_str);
        assert_eq!(record.fee_base, expected_fee);
        assert_eq!(record.buyer_total_base, expected_total);
        assert_eq!(record.preview_content_type, expected_ct);
        assert!(verify_seller_token(seller_token, &record.seller_token_hash));
        assert!(!verify_seller_token("wrong-token", &record.seller_token_hash));

        // Download ciphertext and preview via Cut #1 local endpoints and roundtrip decrypt.
        let ct_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{}/ciphertext", drop_id.as_str()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ct_resp.status(), StatusCode::OK);
        let ct_bytes = axum::body::to_bytes(ct_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(sha256_hex(&ct_bytes), manifest.ciphertext_sha256);

        let decrypted =
            decrypt_blob_for_verification(&ct_bytes, &k_bytes, &salt_bytes).unwrap();
        assert_eq!(decrypted.as_slice(), raw_bytes);
        assert_eq!(sha256_hex(&decrypted), manifest.plaintext_sha256);

        let preview_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{}/preview", drop_id.as_str()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preview_resp.status(), StatusCode::OK);
        assert_eq!(
            preview_resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(expected_ct)
        );

        // Zero-retention scan across raw SQLite file + WAL (strings AND raw binary K/salt).
        let mut raw_db_bytes = std::fs::read(temp.path().join("kagidrop.db")).unwrap();
        if let Ok(wal) = std::fs::read(temp.path().join("kagidrop.db-wal")) {
            raw_db_bytes.extend_from_slice(&wal);
        }
        let raw_db_lossy = String::from_utf8_lossy(&raw_db_bytes);
        assert!(!raw_db_lossy.contains(salt_b64url), "salt string leaked to SQLite!");
        assert!(!raw_db_lossy.contains(seller_token), "seller_token leaked to SQLite!");
        assert!(!raw_db_lossy.contains(&k_hex), "K hex leaked to SQLite!");
        assert!(
            !raw_db_lossy.contains("KAGIDROP_SECRET_PLAINTEXT_MARKER_998877"),
            "plaintext marker leaked to SQLite!"
        );
        assert!(
            !raw_db_bytes.windows(32).any(|w| w == k_bytes.as_slice()),
            "raw binary K leaked to SQLite!"
        );
        assert!(
            !raw_db_bytes.windows(16).any(|w| w == salt_bytes.as_slice()),
            "raw binary salt leaked to SQLite!"
        );

        assert_no_blob_leaks_or_tmp_files(
            &temp.path().join("blobs"),
            &[
                salt_b64url,
                seller_token,
                &k_hex,
                "KAGIDROP_SECRET_PLAINTEXT_MARKER_998877",
            ],
            &[k_bytes.as_slice(), salt_bytes.as_slice()],
        );

        captured_secrets.push((
            seller_token.to_string(),
            salt_b64url.to_string(),
            k_bytes.to_vec(),
            salt_bytes.to_vec(),
        ));
    }

    // Verify captured tracing JSON logs were emitted and never contain any secret strings.
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).to_string();
    assert!(
        !logs.trim().is_empty(),
        "expected tracing JSON log output from POST /api/drops"
    );
    assert!(
        logs.contains("/api/drops"),
        "expected /api/drops route log line in captured tracing output: {logs}"
    );
    for (seller_token, salt_b64url, k_raw, _) in &captured_secrets {
        let k_hex = hex::encode(k_raw);
        assert!(!logs.contains(seller_token), "seller_token leaked in tracing logs");
        assert!(!logs.contains(salt_b64url), "salt_b64url leaked in tracing logs");
        assert!(!logs.contains(&k_hex), "preimage K leaked in tracing logs");
        assert!(
            !logs.contains("KAGIDROP_SECRET_PLAINTEXT_MARKER_998877"),
            "plaintext leaked in tracing logs"
        );
    }

    // Verify exact Fiber JSON-RPC new_invoice payloads including default 86400s -> 0x15180.
    let calls = rpc_state.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for (idx, expected_amount_hex) in [
        (0, "0x989680"),
        (1, "0xf4240"),
        (2, "0x4c4b40"),
        (3, "0xee6b280"),
    ] {
        let req = &calls[idx];
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["method"], "new_invoice");
        let p0 = req["params"][0].as_object().unwrap();
        assert!(!p0.contains_key("payment_preimage"));
        assert_eq!(p0["currency"], "Fibt");
        assert_eq!(p0["hash_algorithm"], "sha256");
        assert_eq!(p0["amount"], expected_amount_hex);
        let expiry_hex = p0["expiry"].as_str().expect("expiry hex");
        let expiry_secs = u64::from_str_radix(
            expiry_hex.strip_prefix("0x").expect("0x prefix"),
            16,
        )
        .expect("valid hex expiry");
        assert!(
            (86_395..=86_400).contains(&expiry_secs),
            "expected default expiry near 86400s (0x15180), got {expiry_hex} ({expiry_secs}s)"
        );
        assert_eq!(p0["final_expiry_delta"], "0x36ee800");
        assert!(p0["payment_hash"].as_str().unwrap().starts_with("0x"));
        assert_eq!(p0["payment_hash"].as_str().unwrap().len(), 66);
        assert_eq!(
            p0["udt_type_script"],
            json!({
                "code_hash": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "hash_type": "type",
                "args": "0x1234"
            })
        );
    }

    rpc_handle.abort();
}

#[tokio::test]
async fn post_api_drops_streams_over_2mib_payload_and_rejects_multichunk_overflow() {
    let temp = TempDirGuard::new("story23_stream_2mib");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    // Set MAX_UPLOAD_BYTES=3_000_000 (> 2 MiB Axum default) and override expiry to 7200s (BLK-2).
    let config = build_test_config(
        temp.path(),
        &seller_url,
        &seller_url,
        &seller_url,
        &[
            ("MAX_UPLOAD_BYTES", "3000000"),
            ("DEFAULT_INVOICE_EXPIRY_SECS", "7200"),
        ],
    );
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    let app = build_router_with_services(
        Arc::clone(&config),
        local_store,
        repo,
        gateway,
        vault.clone(),
    );

    // 2.5 MiB stored ZIP exceeds Axum's 2 MiB default limit and streams in 64 KiB chunks.
    let big_zip = make_large_stored_zip_bytes(2_500_000);
    assert!(big_zip.len() > 2 * 1024 * 1024 && big_zip.len() <= 3_000_000);
    let boundary = "----stream2mib";
    let multipart_bytes = build_multipart_body(
        boundary,
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("big-pack.zip"), &big_zip),
        ],
    );
    let stream = ReaderStream::with_capacity(std::io::Cursor::new(multipart_bytes), 64 * 1024);
    let req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from_stream(stream))
        .unwrap();

    let (status, _, json) = read_body_json(app.clone().oneshot(req).await.unwrap()).await;
    assert_eq!(status, StatusCode::CREATED, "expected >2MiB stream to succeed: {json}");
    let drop_id = DropId::parse(json["drop_id"].as_str().unwrap()).unwrap();
    let salt_bytes = decode_salt_b64url(json["salt_b64url"].as_str().unwrap()).unwrap();
    let manifest: AttestationManifest = serde_json::from_value(json["manifest"].clone()).unwrap();
    let k_bytes = vault.get(&drop_id).await.unwrap();

    let ct_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}/ciphertext", drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ct_resp.status(), StatusCode::OK);
    let ct_bytes = axum::body::to_bytes(ct_resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let decrypted = decrypt_blob_for_verification(&ct_bytes, &k_bytes, &salt_bytes).unwrap();
    assert_eq!(sha256_hex(&decrypted), manifest.plaintext_sha256);
    assert_eq!(decrypted.as_slice(), big_zip.as_slice());

    // Verify custom BLK-2 DEFAULT_INVOICE_EXPIRY_SECS=7200 alignment (`expiry` ~= 7200s, allowing clock tick across attestation).
    {
        let calls = rpc_state.calls.lock().unwrap();
        let expiry_hex = calls[0]["params"][0]["expiry"]
            .as_str()
            .expect("expiry hex string");
        let stripped = expiry_hex.strip_prefix("0x").expect("0x prefix");
        let expiry_secs = u64::from_str_radix(stripped, 16).expect("valid hex expiry");
        assert!(
            (7190..=7200).contains(&expiry_secs),
            "expected invoice expiry close to 7200s (0x1c20), got {expiry_hex} ({expiry_secs}s)"
        );
    }

    // Multi-chunk stream exceeding MAX_UPLOAD_BYTES (3_000_001 bytes across 64 KiB chunks) -> 413.
    let overflow_payload = vec![0x55u8; 3_000_001];
    let overflow_bytes = build_multipart_body(
        "----stream413",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("too-large.zip"), &overflow_payload),
        ],
    );
    let overflow_stream =
        ReaderStream::with_capacity(std::io::Cursor::new(overflow_bytes), 64 * 1024);
    let overflow_req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=----stream413")
        .body(Body::from_stream(overflow_stream))
        .unwrap();
    let (status, _, json) = read_body_json(app.oneshot(overflow_req).await.unwrap()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json["error"]["code"], "PAYLOAD_TOO_LARGE");

    rpc_handle.abort();
}

#[tokio::test]
async fn post_api_drops_rejects_invalid_prices_multipart_edges_and_unwired_503() {
    let temp = TempDirGuard::new("story23_400");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    let config = build_test_config(temp.path(), &seller_url, &seller_url, &seller_url, &[]);
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    // Unwired router (`build_router_with_storage`) returns canonical 503 SERVICE_UNAVAILABLE.
    let unwired_app = build_router_with_storage(
        Arc::clone(&config),
        local_store.clone(),
        repo.clone(),
    );
    let (status, _, json) = read_body_json(
        unwired_app
            .oneshot(build_post_drop_request("----unwired", Vec::new(), &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["error"]["code"], "SERVICE_UNAVAILABLE");

    let app = build_router_with_services(config, local_store, repo.clone(), gateway, vault.clone());
    let png = make_sample_png_bytes();

    // Non-multipart Content-Type returns canonical JSON 400 INVALID_INPUT.
    let bad_ct_req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let (status, _, json) = read_body_json(app.clone().oneshot(bad_ct_req).await.unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    for invalid_price in ["0", "999999", "100000000001", "abc", "-1000000"] {
        let boundary = "----badprice";
        let body = build_multipart_body(
            boundary,
            vec![
                ("net_udt_base", None, invalid_price.as_bytes()),
                ("file", Some("ok.png"), &png),
            ],
        );
        let req = build_post_drop_request(boundary, body, &[]);
        let (status, _, json) = read_body_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "price={invalid_price}");
        assert_eq!(json["error"]["code"], "INVALID_UDT_PRICE");
    }

    // >64-byte net_udt_base and non-UTF8 net_udt_base rejected with 400 INVALID_INPUT.
    let oversized_price = "1".repeat(65);
    let body_long_price = build_multipart_body(
        "----longprice",
        vec![
            ("net_udt_base", None, oversized_price.as_bytes()),
            ("file", Some("ok.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----longprice", body_long_price, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    let body_non_utf8 = build_multipart_body(
        "----nonutf8",
        vec![
            ("net_udt_base", None, &[0xff, 0xfe, 0xfd]),
            ("file", Some("ok.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----nonutf8", body_non_utf8, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    // Duplicate net_udt_base and duplicate file fields rejected cleanly.
    let body_dup_price = build_multipart_body(
        "----dupprice",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("net_udt_base", None, b"10000000"),
            ("file", Some("ok.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----dupprice", body_dup_price, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    let body_dup_file = build_multipart_body(
        "----dupfile",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("a.png"), &png),
            ("file", Some("b.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----dupfile", body_dup_file, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    // Malicious path-traversal filename rejected early BEFORE buffering chunks.
    let body_bad_filename = build_multipart_body(
        "----badfname",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("../../etc/passwd"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----badfname", body_bad_filename, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    // Missing net_udt_base / missing file / unexpected extra field.
    let body_no_price = build_multipart_body("----noprice", vec![("file", Some("ok.png"), &png)]);
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----noprice", body_no_price, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_UDT_PRICE");

    let body_no_file =
        build_multipart_body("----nofile", vec![("net_udt_base", None, b"10000000")]);
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----nofile", body_no_file, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    let body_extra = build_multipart_body(
        "----extra",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("evil_field", None, b"ignored"),
            ("file", Some("ok.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----extra", body_extra, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "INVALID_INPUT");

    assert!(rpc_state.calls.lock().unwrap().is_empty());
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    assert!(vault.is_empty().await);

    // Omitted file_name() in Content-Disposition falls back to "deliverable" and succeeds.
    let raw_no_fname =
        "------nofname\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n10000000\r\n------nofname\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\n"
            .to_string();
    let mut no_fname_bytes = raw_no_fname.into_bytes();
    no_fname_bytes.extend_from_slice(&png);
    no_fname_bytes.extend_from_slice(b"\r\n------nofname--\r\n");
    let (status, _, json) = read_body_json(
        app.oneshot(build_post_drop_request("----nofname", no_fname_bytes, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(json["manifest"]["filename"], "deliverable");

    rpc_handle.abort();
}

#[tokio::test]
async fn post_api_drops_rejects_oversized_payload_413_and_bombs_422() {
    let temp = TempDirGuard::new("story23_413_422");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    let config = build_test_config(
        temp.path(),
        &seller_url,
        &seller_url,
        &seller_url,
        &[("MAX_UPLOAD_BYTES", "4096")],
    );
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    let app = build_router_with_services(config, local_store, repo.clone(), gateway, vault.clone());

    // Exact boundary 4096-byte PNG? Use 4097 bytes -> 413 payload exceeding MAX_UPLOAD_BYTES=4096.
    let too_big = vec![0x42u8; 4097];
    let body_big = build_multipart_body(
        "----big",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("big.png"), &too_big),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----big", body_big, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json["error"]["code"], "PAYLOAD_TOO_LARGE");

    // 422 invalid magic signature.
    let body_bad_magic = build_multipart_body(
        "----magic",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("fake.png"), b"definitely-not-a-png-file"),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----magic", body_bad_magic, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json["error"]["code"], "ANTI_BOMB_REJECTED");

    // 422 ZIP bomb (>100:1 compression ratio).
    let bomb = make_zip_bomb_bytes();
    assert!(bomb.len() < 4096);
    let body_bomb = build_multipart_body(
        "----bomb",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("bomb.zip"), &bomb),
        ],
    );
    let (status, _, json) = read_body_json(
        app.clone()
            .oneshot(build_post_drop_request("----bomb", body_bomb, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json["error"]["code"], "ANTI_BOMB_REJECTED");

    assert!(rpc_state.calls.lock().unwrap().is_empty());
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    assert!(vault.is_empty().await);

    rpc_handle.abort();
}

#[tokio::test]
async fn post_api_drops_enforces_single_slot_semaphore_prebody_429_connect_info_and_eviction() {
    let temp = TempDirGuard::new("story23_429");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    let config = build_test_config(
        temp.path(),
        &seller_url,
        &seller_url,
        &seller_url,
        &[
            ("RATE_LIMIT_DROPS_PER_MIN", "1"),
            ("RATE_LIMIT_DROPS_BURST", "2"),
        ],
    );
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    let drop_service = Arc::new(DropService::new(
        Arc::clone(&config),
        local_store.clone(),
        repo.clone(),
        gateway,
        vault,
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&config),
        local_store,
        repo,
        Arc::clone(&drop_service),
    );
    let png = make_sample_png_bytes();

    // 1. Pre-body semaphore ordering: even with non-multipart JSON body, held permit returns 429 WORKER_BUSY.
    let held_permit = drop_service.try_acquire_attestation_permit().unwrap();
    let prebody_sem_req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", "203.0.113.50")
        .body(Body::from("{}"))
        .unwrap();
    let (status, headers, json) = read_body_json(app.clone().oneshot(prebody_sem_req).await.unwrap()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        headers.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
        Some("5")
    );
    assert_eq!(json["error"]["code"], "WORKER_BUSY");
    assert_eq!(json["error"]["retry_after_secs"], 5);
    drop(held_permit);

    // 2. ConnectInfo<SocketAddr> spoofing test through POST /api/drops route:
    // Direct public peer rotating X-Forwarded-For MUST still hit 429 RATE_LIMITED on public_peer.
    let public_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)), 4321);
    for idx in 0..2 {
        let mut req = build_post_drop_request(
            "----pub",
            build_multipart_body(
                "----pub",
                vec![
                    ("net_udt_base", None, b"10000000"),
                    ("file", Some("ok.png"), &png),
                ],
            ),
            &[("x-forwarded-for", &format!("192.0.2.{}", 10 + idx))],
        );
        req.extensions_mut().insert(ConnectInfo(public_peer));
        let (status, _, _) = read_body_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    // 3rd request with invalid Content-Type from same public_peer + different XFF MUST fail pre-body with 429 RATE_LIMITED!
    let mut prebody_rl_req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", "192.0.2.99")
        .body(Body::from("{}"))
        .unwrap();
    prebody_rl_req.extensions_mut().insert(ConnectInfo(public_peer));
    let (status, headers, json) = read_body_json(app.clone().oneshot(prebody_rl_req).await.unwrap()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        headers.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
        Some("5")
    );
    assert_eq!(json["error"]["code"], "RATE_LIMITED");
    assert_eq!(json["error"]["retry_after_secs"], 5);

    // 3. Trusted IPv4-mapped IPv6 proxy (`::ffff:172.18.0.2`) honors rightmost X-Forwarded-For across multiple headers.
    let mapped_proxy = SocketAddr::new(
        IpAddr::V6(Ipv4Addr::new(172, 18, 0, 2).to_ipv6_mapped()),
        54321,
    );
    let mut proxied_req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=----mapped")
        .header("x-forwarded-for", "203.0.113.200")
        .header("x-forwarded-for", "192.0.2.5, 203.0.113.201")
        .body(Body::from(build_multipart_body(
            "----mapped",
            vec![
                ("net_udt_base", None, b"10000000"),
                ("file", Some("ok.png"), &png),
            ],
        )))
        .unwrap();
    proxied_req.extensions_mut().insert(ConnectInfo(mapped_proxy));
    let (status, _, _) = read_body_json(app.oneshot(proxied_req).await.unwrap()).await;
    assert_eq!(status, StatusCode::CREATED);

    // 4. Unit checks for extract_client_ip edge cases (malformed rightmost entry does NOT fall back leftward; x-real-ip is ignored).
    let mut bad_tail_headers = HeaderMap::new();
    bad_tail_headers.append(
        "x-forwarded-for",
        HeaderValue::from_static("1.1.1.1, not-an-ip"),
    );
    bad_tail_headers.insert("x-real-ip", HeaderValue::from_static("203.0.113.77"));
    assert_eq!(
        extract_client_ip(&bad_tail_headers, Some(mapped_proxy)),
        IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2))
    );

    let mut ipv6_headers = HeaderMap::new();
    ipv6_headers.insert("x-real-ip", HeaderValue::from_static("2001:db8::42"));
    let ula_proxy = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2)),
        8080,
    );
    assert_eq!(
        extract_client_ip(&ipv6_headers, Some(ula_proxy)),
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2))
    );

    let mut ula_xff_headers = HeaderMap::new();
    ula_xff_headers.insert("x-forwarded-for", HeaderValue::from_static("2001:db8::42"));
    assert_eq!(
        extract_client_ip(&ula_xff_headers, Some(ula_proxy)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0x42))
    );

    // 5. IpRateLimiter bounded eviction past 10,000 tracked IPs.
    let limiter = IpRateLimiter::new(10, 1);
    for i in 0..10_050u32 {
        let ip = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i));
        limiter.check(ip).await.unwrap();
    }

    rpc_handle.abort();
}

struct FailingPreviewBlobStore {
    inner: Arc<LocalBlobStore>,
    deleted_drops: Arc<Mutex<Vec<DropId>>>,
}

#[async_trait]
impl BlobStore for FailingPreviewBlobStore {
    async fn put_ciphertext(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError> {
        self.inner.put_ciphertext(drop_id, bytes).await
    }

    async fn put_preview(
        &self,
        _drop_id: &DropId,
        _bytes: Vec<u8>,
        _content_type: &str,
    ) -> Result<StoredBlobRef, DomainError> {
        Err(DomainError::Storage("simulated R2 put_preview failure".to_string()))
    }

    async fn open_preview(
        &self,
        drop_id: &DropId,
        object_key: &str,
        content_type: &str,
    ) -> Result<BlobStream, DomainError> {
        self.inner.open_preview(drop_id, object_key, content_type).await
    }

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError> {
        self.inner.open_ciphertext(drop_id, object_key).await
    }

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError> {
        self.deleted_drops.lock().unwrap().push(drop_id.clone());
        self.inner.delete_drop_blobs(drop_id).await
    }

    fn public_preview_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_preview_url(drop_id, object_key)
    }

    fn public_ciphertext_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_ciphertext_url(drop_id, object_key)
    }
}

struct FailingCiphertextBlobStore {
    inner: Arc<LocalBlobStore>,
    deleted_drops: Arc<Mutex<Vec<DropId>>>,
}

#[async_trait]
impl BlobStore for FailingCiphertextBlobStore {
    async fn put_ciphertext(
        &self,
        _drop_id: &DropId,
        _bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError> {
        Err(DomainError::Storage("simulated R2 put_ciphertext failure".to_string()))
    }

    async fn put_preview(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<StoredBlobRef, DomainError> {
        self.inner.put_preview(drop_id, bytes, content_type).await
    }

    async fn open_preview(
        &self,
        drop_id: &DropId,
        object_key: &str,
        content_type: &str,
    ) -> Result<BlobStream, DomainError> {
        self.inner.open_preview(drop_id, object_key, content_type).await
    }

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError> {
        self.inner.open_ciphertext(drop_id, object_key).await
    }

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError> {
        self.deleted_drops.lock().unwrap().push(drop_id.clone());
        self.inner.delete_drop_blobs(drop_id).await
    }

    fn public_preview_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_preview_url(drop_id, object_key)
    }

    fn public_ciphertext_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_ciphertext_url(drop_id, object_key)
    }
}

struct FailingInsertRepo {
    inner: Arc<SqliteDropRepository>,
}

#[async_trait]
impl DropRepository for FailingInsertRepo {
    async fn insert_drop(&self, _record: &DropRecord) -> Result<(), DomainError> {
        Err(DomainError::Internal("simulated SQLite insert failure".to_string()))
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
        drop_id: &DropId,
        hold_invoice: &str,
        manifest_json: &str,
        expiry_unix: i64,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        self.inner
            .update_reissued_invoice(drop_id, hold_invoice, manifest_json, expiry_unix, updated_at)
            .await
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
async fn post_api_drops_zero_orphan_rollback_on_rpc_storage_and_db_failures() {
    let temp = TempDirGuard::new("story23_rollback");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    let config = build_test_config(temp.path(), &seller_url, &seller_url, &seller_url, &[]);
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let png = make_sample_png_bytes();

    // Case A: new_invoice RPC fails -> 502, 0 DB rows, 0 vault entries, 0 local blobs.
    *rpc_state.fail_new_invoice_rpc.lock().unwrap() = Some((
        StatusCode::OK,
        json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"seller node down"}}),
    ));
    let app_rpc_fail = build_router_with_services(
        Arc::clone(&config),
        local_store.clone(),
        repo.clone(),
        Arc::clone(&gateway),
        vault.clone(),
    );
    let body_a = build_multipart_body(
        "----rpca",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("a.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app_rpc_fail
            .oneshot(build_post_drop_request("----rpca", body_a, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(json["error"]["code"], "FIBER_RPC_ERROR");
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    assert!(vault.is_empty().await);

    // Case B: BlobStore fails on put_preview -> 502 + delete_drop_blobs + cancel_invoice ("result": null supported!).
    *rpc_state.fail_new_invoice_rpc.lock().unwrap() = None;
    *rpc_state.cancel_returns_null_result.lock().unwrap() = true;
    rpc_state.calls.lock().unwrap().clear();
    let deleted_drops = Arc::new(Mutex::new(Vec::new()));
    let failing_store: Arc<dyn BlobStore> = Arc::new(FailingPreviewBlobStore {
        inner: local_store.clone(),
        deleted_drops: Arc::clone(&deleted_drops),
    });
    let app_blob_fail = build_router_with_services(
        Arc::clone(&config),
        failing_store,
        repo.clone(),
        Arc::clone(&gateway),
        vault.clone(),
    );
    let body_b = build_multipart_body(
        "----blobb",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("b.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app_blob_fail
            .oneshot(build_post_drop_request("----blobb", body_b, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(json["error"]["code"], "STORAGE_ERROR");
    assert_eq!(deleted_drops.lock().unwrap().len(), 1);
    assert!(vault.is_empty().await);
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    {
        let calls = rpc_state.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["method"], "new_invoice");
        assert_eq!(calls[1]["method"], "cancel_invoice");
        assert_eq!(
            calls[1]["params"][0]["payment_hash"],
            calls[0]["params"][0]["payment_hash"]
        );
    }

    // Case B2: BlobStore fails on put_ciphertext AFTER preview was written -> 502 + delete_drop_blobs removes preview/dir + cancel_invoice.
    rpc_state.calls.lock().unwrap().clear();
    let deleted_drops_ct = Arc::new(Mutex::new(Vec::new()));
    let failing_ct_store: Arc<dyn BlobStore> = Arc::new(FailingCiphertextBlobStore {
        inner: local_store.clone(),
        deleted_drops: Arc::clone(&deleted_drops_ct),
    });
    let app_ct_fail = build_router_with_services(
        Arc::clone(&config),
        failing_ct_store,
        repo.clone(),
        Arc::clone(&gateway),
        vault.clone(),
    );
    let body_b2 = build_multipart_body(
        "----blobct",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("ct-fail.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app_ct_fail
            .oneshot(build_post_drop_request("----blobct", body_b2, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(json["error"]["code"], "STORAGE_ERROR");
    assert_eq!(deleted_drops_ct.lock().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_dir(temp.path().join("blobs").join("drops"))
            .map(|d| d.count())
            .unwrap_or(0),
        0,
        "partial preview/drop directory must be deleted when put_ciphertext fails"
    );
    assert!(vault.is_empty().await);
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    {
        let calls = rpc_state.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["method"], "new_invoice");
        assert_eq!(calls[1]["method"], "cancel_invoice");
        assert_eq!(
            calls[1]["params"][0]["payment_hash"],
            calls[0]["params"][0]["payment_hash"]
        );
    }

    // Case C: SQLite insert fails -> 500, vault purged, blobs deleted, Hold Invoice cancelled.
    rpc_state.calls.lock().unwrap().clear();
    let failing_repo: Arc<dyn DropRepository> = Arc::new(FailingInsertRepo { inner: repo.clone() });
    let app_db_fail = build_router_with_services(
        Arc::clone(&config),
        local_store.clone(),
        failing_repo,
        gateway,
        vault.clone(),
    );
    let body_c = build_multipart_body(
        "----dbc",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("c.png"), &png),
        ],
    );
    let (status, _, json) = read_body_json(
        app_db_fail
            .oneshot(build_post_drop_request("----dbc", body_c, &[]))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(json["error"]["code"], "INTERNAL_ERROR");
    assert!(vault.is_empty().await);
    assert!(repo.list_recent_drops(10).await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(temp.path().join("blobs").join("drops"))
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );
    {
        let calls = rpc_state.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["method"], "new_invoice");
        assert_eq!(calls[1]["method"], "cancel_invoice");
        assert_eq!(
            calls[1]["params"][0]["payment_hash"],
            calls[0]["params"][0]["payment_hash"]
        );
    }

    rpc_handle.abort();
}

#[tokio::test]
async fn ram_vault_fnn_rpc_client_and_udt_hex_validation_work_end_to_end() {
    // 1. Verify RamPreimageVault operations and redacted Debug.
    let vault = RamPreimageVault::new();
    let drop_id = DropId::new();
    let secret = Zeroizing::new([0xabu8; 32]);
    vault.insert(&drop_id, secret.clone()).await;
    vault.set_withhold_settle(&drop_id, true).await;
    assert_eq!(vault.len().await, 1);
    assert!(vault.contains(&drop_id).await);
    assert!(vault.is_withhold_settle(&drop_id).await);
    assert_eq!(vault.get(&drop_id).await.unwrap().as_slice(), secret.as_slice());

    let dbg = format!("{vault:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("abab"));

    vault.remove(&drop_id).await;
    assert!(vault.is_empty().await);
    assert!(!vault.is_withhold_settle(&drop_id).await);

    // 2. Verify Story 2.2/2.3 AppConfig UDT hex, hash_type, and expiry validation.
    let temp = TempDirGuard::new("story23_fnn");
    let make_vars = |udt_json: &str, expiry: Option<&str>| {
        let mut m = HashMap::from([
            ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
            (
                "WORKER_ED25519_PRIVKEY".to_string(),
                EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
            ),
            (
                "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
                derived_pubkey_hex(),
            ),
            ("UDT_TYPE_SCRIPT_JSON".to_string(), udt_json.to_string()),
        ]);
        if let Some(exp) = expiry {
            m.insert("DEFAULT_INVOICE_EXPIRY_SECS".to_string(), exp.to_string());
        }
        m
    };

    assert!(matches!(
        AppConfig::from_map(&make_vars(
            r#"{"code_hash":"0x0000000000000000000000000000000000000000000000000000000000000000","hash_type":"type","args":"0xabc"}"#,
            None,
        )),
        Err(ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            ..
        })
    ));
    assert!(matches!(
        AppConfig::from_map(&make_vars(
            r#"{"code_hash":"0x0000000000000000000000000000000000000000000000000000000000000000","hash_type":"bogus","args":"0x1234"}"#,
            None,
        )),
        Err(ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            ..
        })
    ));
    let normalized_cfg = AppConfig::from_map(&make_vars(
        r#"{"code_hash":"0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","hash_type":" data1 ","args":"0xABCD"}"#,
        None,
    ))
    .unwrap();
    assert_eq!(normalized_cfg.udt_type_script.code_hash, format!("0x{}", "aa".repeat(32)));
    assert_eq!(normalized_cfg.udt_type_script.hash_type, "data1");
    assert_eq!(normalized_cfg.udt_type_script.args, "0xabcd");

    let too_large_expiry = (MAX_JS_SAFE_INTEGER / 2 + 1).to_string();
    assert!(matches!(
        AppConfig::from_map(&make_vars(
            r#"{"code_hash":"0x0000000000000000000000000000000000000000000000000000000000000000","hash_type":"type","args":"0x"}"#,
            Some(&too_large_expiry),
        )),
        Err(ConfigError::Invalid {
            key: "DEFAULT_INVOICE_EXPIRY_SECS",
            ..
        })
    ));

    // 3. Comprehensive FnnRpcClient wire-format, edge-case, and failure coverage.
    #[derive(Clone, Default)]
    struct ScriptedRpcModes {
        seller_mode: String,
        buyer_mode: String,
        seller_get_payment_polls: usize,
    }

    let modes = Arc::new(Mutex::new(ScriptedRpcModes::default()));
    let recorded = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "aa".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x1234".to_string(),
    };

    let seller_calls = Arc::clone(&recorded);
    let seller_modes = Arc::clone(&modes);
    let seller_app = Router::new().route(
        "/",
        post(move |Json(req): Json<Value>| {
            let calls = Arc::clone(&seller_calls);
            let modes = Arc::clone(&seller_modes);
            async move {
                let method = req["method"].as_str().unwrap().to_string();
                let id = req["id"].clone();
                calls.lock().unwrap().push(("seller".to_string(), req.clone()));
                let mut m = modes.lock().unwrap();
                match (method.as_str(), m.seller_mode.as_str()) {
                    (_, "http_500_secret") => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Body::from("upstream failed payment_preimage=0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"),
                    ).into_response(),
                    (_, "invalid_json") => (StatusCode::OK, Body::from("not-json")).into_response(),
                    (_, "wrong_id") => Json(json!({ "jsonrpc": "2.0", "id": 999999, "result": {} })).into_response(),
                    ("new_invoice", "null_result") => Json(json!({ "jsonrpc": "2.0", "id": id, "result": null })).into_response(),
                    ("new_invoice", "empty_invoice") => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "invoice_address": "   " } })).into_response(),
                    ("new_invoice", _) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "invoice_address": "fib1sellerhold01" } })).into_response(),
                    ("get_invoice", "null_status_fallback") => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "status": null,
                            "invoice": { "status": "Paid" },
                            "tlc_expiry": "0x0"
                        }
                    })).into_response(),
                    ("get_invoice", _) => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "status": "Received",
                            "tlcs": [{ "expiry": "0x0" }, { "expiry": null, "expiry_ms": "0x19a66b3a800" }]
                        }
                    })).into_response(),
                    ("settle_invoice", "err_with_secret") => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32001,
                            "message": "bad payment_preimage=0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                        }
                    })).into_response(),
                    ("settle_invoice", _) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": null })).into_response(),
                    ("cancel_invoice", _) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": null })).into_response(),
                    ("send_payment", "rebalance_inflight_then_success") => {
                        m.seller_get_payment_polls = 0;
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "Inflight", "fee": "0x3a98" } })).into_response()
                    }
                    ("send_payment", "rebalance_failed") => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "Failed" } })).into_response(),
                    ("send_payment", "rebalance_inflight_then_fail") => {
                        m.seller_get_payment_polls = 0;
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "Created" } })).into_response()
                    }
                    ("send_payment", _) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "Success", "fee": "0x249f0" } })).into_response(),
                    ("get_payment", "rebalance_inflight_then_success") => {
                        m.seller_get_payment_polls += 1;
                        let st = if m.seller_get_payment_polls >= 2 { "Success" } else { "Inflight" };
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": st, "fee": "0x3a98" } })).into_response()
                    }
                    ("get_payment", "rebalance_inflight_then_fail") => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "Failed" } })).into_response(),
                    ("list_channels", _) => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "channels": [{
                                "channel_id": "0xch_seller",
                                "state": "ChannelReady",
                                "local_balance": "0x100",
                                "remote_balance": "0x200",
                                "pending_tlcs": [{ "amount": "0x50" }],
                                "funding_udt_type_script": {
                                    "code_hash": "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                                    "hash_type": "type",
                                    "args": "0x1234"
                                }
                            }]
                        }
                    })).into_response(),
                    _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
                }
            }
        }),
    );

    let buyer_calls = Arc::clone(&recorded);
    let buyer_modes = Arc::clone(&modes);
    let buyer_app = Router::new().route(
        "/",
        post(move |Json(req): Json<Value>| {
            let calls = Arc::clone(&buyer_calls);
            let modes = Arc::clone(&buyer_modes);
            async move {
                let method = req["method"].as_str().unwrap().to_string();
                let id = req["id"].clone();
                calls.lock().unwrap().push(("buyer".to_string(), req.clone()));
                let mode = modes.lock().unwrap().buyer_mode.clone();
                let result = match (method.as_str(), mode.as_str()) {
                    ("new_invoice", _) => json!({ "invoice_address": "fib1rebalance01" }),
                    ("cancel_invoice", _) => Value::Null,
                    ("send_payment", _) => json!({ "status": "Inflight", "fee": "0x249f0" }),
                    ("get_payment", _) => json!({
                        "status": "Success",
                        "fee": "0x249f0",
                        "payment_preimage": "0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"
                    }),
                    ("list_channels", _) => json!({
                        "channels": [
                            {
                                "channel_id": "0xch_ready_udt",
                                "state": { "state_name": "CHANNEL_READY" },
                                "local_balance": "0x3e8",
                                "remote_balance": "0x1f4",
                                "udt_type_script": {
                                    "code_hash": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                    "hash_type": "type",
                                    "args": "0x1234"
                                }
                            },
                            {
                                "channel_id": "0xch_missing_state",
                                "local_balance": "0x999",
                                "remote_balance": "0x999",
                                "udt_type_script": {
                                    "code_hash": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                    "hash_type": "type",
                                    "args": "0x1234"
                                }
                            },
                            {
                                "channel_id": "0xch_corrupt_balance",
                                "state": "ChannelReady",
                                "local_balance": "not-hex",
                                "remote_balance": "0x10",
                                "udt_type_script": {
                                    "code_hash": "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                    "hash_type": "type",
                                    "args": "0x1234"
                                }
                            },
                            {
                                "channel_id": "0xch_wrong_udt",
                                "state": "ChannelReady",
                                "local_balance": "0x999",
                                "remote_balance": "0x999",
                                "udt_type_script": {
                                    "code_hash": "0x0000000000000000000000000000000000000000000000000000000000000000",
                                    "hash_type": "type",
                                    "args": "0x"
                                }
                            }
                        ]
                    }),
                    _ => json!({}),
                };
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }
        }),
    );

    let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seller_addr = seller_listener.local_addr().unwrap();
    let seller_task = tokio::spawn(async move {
        let _ = axum::serve(seller_listener, seller_app).await;
    });

    let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let buyer_addr = buyer_listener.local_addr().unwrap();
    let buyer_task = tokio::spawn(async move {
        let _ = axum::serve(buyer_listener, buyer_app).await;
    });

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let cfg = build_test_config(
        temp.path(),
        &format!("http://{buyer_addr}"),
        &format!("http://{closed_addr}"),
        &format!("http://{seller_addr}"),
        &[],
    );
    let client = FnnRpcClient::from_app_config(&cfg).unwrap();

    // Validation rejections in seller_new_hold_invoice.
    assert!(matches!(
        client
            .seller_new_hold_invoice(HoldInvoiceParams {
                amount_udt_base: 0,
                payment_hash_hex: "aa".repeat(32),
                description: "d".to_string(),
                expiry_secs: 86_400,
                final_expiry_delta_ms: 57_600_000,
                udt_type_script: udt.clone(),
            })
            .await,
        Err(DomainError::InvalidPrice(_))
    ));
    assert!(matches!(
        client
            .seller_new_hold_invoice(HoldInvoiceParams {
                amount_udt_base: 1_000_000,
                payment_hash_hex: "aa".repeat(32),
                description: "d".to_string(),
                expiry_secs: 0,
                final_expiry_delta_ms: 57_600_000,
                udt_type_script: udt.clone(),
            })
            .await,
        Err(DomainError::InvalidInput(_))
    ));
    assert!(matches!(
        client
            .seller_new_hold_invoice(HoldInvoiceParams {
                amount_udt_base: 1_000_000,
                payment_hash_hex: "aa".repeat(32),
                description: "d".to_string(),
                expiry_secs: 86_400,
                final_expiry_delta_ms: 57_599_999,
                udt_type_script: udt.clone(),
            })
            .await,
        Err(DomainError::Internal(_))
    ));

    // Happy hold invoice + get_invoice + settle_invoice (result: null) + cancel_invoice (result: null).
    let created = client
        .seller_new_hold_invoice(HoldInvoiceParams {
            amount_udt_base: 10_000_000,
            payment_hash_hex: "AA".repeat(32),
            description: "KagiDrop #test".to_string(),
            expiry_secs: 86_400,
            final_expiry_delta_ms: 57_600_000,
            udt_type_script: udt.clone(),
        })
        .await
        .unwrap();
    assert_eq!(created.hold_invoice, "fib1sellerhold01");

    let inv_state = client.seller_get_invoice(&"aa".repeat(32)).await.unwrap();
    assert_eq!(inv_state.status, FiberInvoiceStatus::Received);
    assert_eq!(inv_state.tlc_expiry_unix, Some(1_762_659_641)); // ignores "0x0" sentinel!

    modes.lock().unwrap().seller_mode = "null_status_fallback".to_string();
    let inv_fallback = client.seller_get_invoice(&"aa".repeat(32)).await.unwrap();
    assert_eq!(inv_fallback.status, FiberInvoiceStatus::Paid);
    assert_eq!(inv_fallback.tlc_expiry_unix, None); // "0x0" sentinel -> None!
    modes.lock().unwrap().seller_mode.clear();

    client
        .seller_settle_invoice(&"aa".repeat(32), &Zeroizing::new([0x11; 32]))
        .await
        .unwrap();
    client.seller_cancel_invoice(&"aa".repeat(32)).await.unwrap();

    // Settle RPC error redacts payment_preimage.
    modes.lock().unwrap().seller_mode = "err_with_secret".to_string();
    let settle_err = client
        .seller_settle_invoice(&"aa".repeat(32), &Zeroizing::new([0xbb; 32]))
        .await
        .unwrap_err()
        .to_string();
    assert!(!settle_err.contains("bbbbbbbb"));
    assert!(settle_err.contains("[REDACTED]"));

    // HTTP 500 error body redacts payment_preimage, invalid JSON, wrong id, null result, empty invoice.
    modes.lock().unwrap().seller_mode = "http_500_secret".to_string();
    let http_err = client.seller_cancel_invoice(&"aa".repeat(32)).await.unwrap_err().to_string();
    assert!(!http_err.contains("dddddddd"));
    assert!(http_err.contains("[REDACTED]"));

    for bad_mode in ["invalid_json", "wrong_id", "null_result", "empty_invoice"] {
        modes.lock().unwrap().seller_mode = bad_mode.to_string();
        assert!(matches!(
            client
                .seller_new_hold_invoice(HoldInvoiceParams {
                    amount_udt_base: 10_000_000,
                    payment_hash_hex: "aa".repeat(32),
                    description: "d".to_string(),
                    expiry_secs: 86_400,
                    final_expiry_delta_ms: 57_600_000,
                    udt_type_script: udt.clone(),
                })
                .await,
            Err(DomainError::UpstreamRpc(_))
        ));
    }
    modes.lock().unwrap().seller_mode.clear();

    // buyer_send_payment trims whitespace & buyer_get_payment normalizes preimage.
    let send_res = client
        .buyer_send_payment("  fib1sellerhold01  ", 151_000, 16)
        .await
        .unwrap();
    assert_eq!(send_res.status, FiberPaymentStatus::Inflight);
    assert_eq!(send_res.fee_base, Some(150_000));

    let pay_res = client.buyer_get_payment(&"aa".repeat(32)).await.unwrap();
    assert_eq!(pay_res.status, FiberPaymentStatus::Success);
    assert_eq!(pay_res.fee_base, Some(150_000));
    assert_eq!(pay_res.payment_preimage_hex.as_deref(), Some("cc".repeat(32).as_str()));

    // execute_reverse_rebalance: async Inflight -> Success polling works.
    modes.lock().unwrap().seller_mode = "rebalance_inflight_then_success".to_string();
    client.execute_reverse_rebalance(1_000_000).await.unwrap();

    // execute_reverse_rebalance: Failed / Inflight->Failed cancels buyer invoice and errors.
    for fail_mode in ["rebalance_failed", "rebalance_inflight_then_fail"] {
        recorded.lock().unwrap().clear();
        modes.lock().unwrap().seller_mode = fail_mode.to_string();
        assert!(matches!(
            client.execute_reverse_rebalance(1_000_000).await,
            Err(DomainError::UpstreamRpc(_))
        ));
        let calls = recorded.lock().unwrap();
        assert!(
            calls.iter().any(|(node, r)| node == "buyer" && r["method"] == "cancel_invoice"),
            "mode={fail_mode} must cancel buyer rebalance invoice on failure"
        );
    }
    modes.lock().unwrap().seller_mode.clear();

    // Assert captured wire payloads from recorded calls.
    {
        recorded.lock().unwrap().clear();
        let _ = client
            .seller_settle_invoice(&"AA".repeat(32), &Zeroizing::new([0x12; 32]))
            .await;
        let _ = client
            .buyer_send_payment(" fib1trimmed ", 151_000, 16)
            .await;
        let _ = client.execute_reverse_rebalance(1_000_000).await;

        let calls = recorded.lock().unwrap();
        let settle_req = calls
            .iter()
            .find(|(n, r)| n == "seller" && r["method"] == "settle_invoice")
            .map(|(_, r)| r)
            .unwrap();
        assert_eq!(settle_req["params"][0]["payment_hash"], format!("0x{}", "aa".repeat(32)));
        assert_eq!(settle_req["params"][0]["payment_preimage"], format!("0x{}", "12".repeat(32)));

        let send_req = calls
            .iter()
            .find(|(n, r)| n == "buyer" && r["method"] == "send_payment")
            .map(|(_, r)| r)
            .unwrap();
        assert_eq!(send_req["params"][0]["invoice"], "fib1trimmed");
        assert_eq!(send_req["params"][0]["max_fee_amount"], "0x24dd8");
        assert_eq!(send_req["params"][0]["max_fee_rate"], "0x10");

        let reb_inv = calls
            .iter()
            .find(|(n, r)| n == "buyer" && r["method"] == "new_invoice")
            .map(|(_, r)| r)
            .unwrap();
        let reb_preimage_hex = reb_inv["params"][0]["payment_preimage"].as_str().unwrap();
        let reb_preimage_bytes = hex::decode(reb_preimage_hex.strip_prefix("0x").unwrap()).unwrap();
        assert_eq!(reb_preimage_bytes.len(), 32);
        assert!(reb_inv["params"][0].get("payment_hash").is_none());
        assert_eq!(reb_inv["params"][0]["allow_mpp"], true);
        assert_eq!(reb_inv["params"][0]["amount"], "0xf4240");
    }

    // node_health fails closed on missing state, ignores corrupt balance, includes pending_tlcs in capacity.
    let health: Vec<NodeHealth> = client.node_health().await;
    assert_eq!(health.len(), 3);
    assert!(health[0].online);
    assert_eq!(health[0].channels.len(), 1);
    assert_eq!(health[0].channels[0].channel_id, "0xch_ready_udt");
    assert_eq!(health[0].channels[0].capacity_base, 1_500);

    assert!(!health[1].online);
    assert!(health[1].channels.is_empty());

    assert!(health[2].online);
    assert_eq!(health[2].channels[0].local_balance_base, 0x100);
    assert_eq!(health[2].channels[0].remote_balance_base, 0x200);
    assert_eq!(health[2].channels[0].capacity_base, 0x100 + 0x200 + 0x50);

    seller_task.abort();
    buyer_task.abort();
}

#[tokio::test]
async fn binary_wires_post_api_drops_connect_info_and_serves_cut1_blobs() {
    let temp = TempDirGuard::new("story23_bin");
    let rpc_state = MockRpcState::default();
    let (seller_url, rpc_handle) = spawn_mock_rpc_server(rpc_state.clone()).await;

    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");

    let db_path = temp.path().join("bin.db");
    let blobs_dir = temp.path().join("blobs");

    let bin_path = env!("CARGO_BIN_EXE_kagidrop-api");
    let child = Command::new(bin_path)
        .env("BIND_ADDR", &bind_addr)
        .env("KAGIDROP_ENV", "test")
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("STORAGE_BACKEND", "local")
        .env("DATABASE_URL", format!("sqlite://{}", db_path.display()))
        .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
        .env("FNN_BUYER_RPC_URL", &seller_url)
        .env("FNN_LSP_RPC_URL", &seller_url)
        .env("FNN_SELLER_RPC_URL", &seller_url)
        .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", derived_pubkey_hex())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn kagidrop-api binary");
    let _guard = ChildKillGuard::new(child);

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{bind_addr}");

    let mut ready = false;
    for _ in 0..40 {
        if let Ok(resp) = http.get(format!("{base_url}/api/config")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "kagidrop-api binary failed to become ready");

    let png = make_sample_png_bytes();
    let boundary = "----binarypost";
    let body = build_multipart_body(
        boundary,
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("bin-test.png"), &png),
        ],
    );

    let post_resp = http
        .post(format!("{base_url}/api/drops"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(post_resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = post_resp.json().await.unwrap();
    let drop_id = created["drop_id"].as_str().unwrap();
    let salt_b64url = created["salt_b64url"].as_str().unwrap();

    // Fetch preview and ciphertext directly from running binary.
    let preview_resp = http
        .get(format!("{base_url}/api/drops/{drop_id}/preview"))
        .send()
        .await
        .unwrap();
    assert_eq!(preview_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        preview_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );

    let ct_resp = http
        .get(format!("{base_url}/api/drops/{drop_id}/ciphertext"))
        .send()
        .await
        .unwrap();
    assert_eq!(ct_resp.status(), reqwest::StatusCode::OK);
    let ct_bytes = ct_resp.bytes().await.unwrap();
    assert_eq!(
        sha256_hex(&ct_bytes),
        created["manifest"]["ciphertext_sha256"].as_str().unwrap()
    );
    assert_eq!(salt_b64url.len(), 22);

    rpc_handle.abort();
}

#[tokio::test]
async fn post_api_drops_tcp_connect_info_concurrent_worker_busy_and_aborted_request_safety() {
    let temp = TempDirGuard::new("story23_tcp_busy");
    let gate_entered = Arc::new(tokio::sync::Notify::new());
    let gate_release = Arc::new(tokio::sync::Notify::new());
    let gate_enabled = Arc::new(Mutex::new(true));

    let entered_clone = Arc::clone(&gate_entered);
    let release_clone = Arc::clone(&gate_release);
    let enabled_clone = Arc::clone(&gate_enabled);

    let rpc_app = Router::new().route(
        "/",
        post(move |Json(req): Json<Value>| {
            let entered = Arc::clone(&entered_clone);
            let release = Arc::clone(&release_clone);
            let enabled = Arc::clone(&enabled_clone);
            async move {
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned().unwrap_or(json!(1));
                match method {
                    "new_invoice" => {
                        let should_gate = {
                            let mut guard = enabled.lock().unwrap();
                            let active = *guard;
                            *guard = false;
                            active
                        };
                        if should_gate {
                            entered.notify_one();
                            release.notified().await;
                        }
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "invoice_address": "fib1tcpgated01" }
                        }))
                    }
                    "cancel_invoice" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": Value::Null
                    })),
                    _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                }
            }
        }),
    );

    let rpc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rpc_addr = rpc_listener.local_addr().unwrap();
    let rpc_handle = tokio::spawn(async move {
        let _ = axum::serve(rpc_listener, rpc_app).await;
    });
    let rpc_url = format!("http://{rpc_addr}");

    let config = build_test_config(temp.path(), &rpc_url, &rpc_url, &rpc_url, &[]);
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gateway: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    let app = build_router_with_services(
        Arc::clone(&config),
        local_store.clone(),
        repo.clone(),
        gateway,
        vault.clone(),
    );
    let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = api_listener.local_addr().unwrap();
    let api_handle = tokio::spawn(async move {
        let _ = axum::serve(
            api_listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let base_url = format!("http://{api_addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let png = make_sample_png_bytes();

    // Start request #1 (which will enter new_invoice and hold the single-slot semaphore permit).
    let client1 = http.clone();
    let url1 = format!("{base_url}/api/drops");
    let body1 = build_multipart_body(
        "----tcpbusy1",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("gated.png"), &png),
        ],
    );
    let req1_task = tokio::spawn(async move {
        client1
            .post(url1)
            .header("content-type", "multipart/form-data; boundary=----tcpbusy1")
            .body(body1)
            .send()
            .await
    });

    gate_entered.notified().await;

    // Concurrent request #2 arrives while #1 holds the attestation/commit slot -> 429 WORKER_BUSY.
    let body2 = build_multipart_body(
        "----tcpbusy2",
        vec![
            ("net_udt_base", None, b"10000000"),
            ("file", Some("concurrent.png"), &png),
        ],
    );
    let resp2 = http
        .post(format!("{base_url}/api/drops"))
        .header("content-type", "multipart/form-data; boundary=----tcpbusy2")
        .body(body2)
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let json2: Value = resp2.json().await.unwrap();
    assert_eq!(json2["error"]["code"], "WORKER_BUSY");

    // Abort client #1 future mid-flight and release mock RPC; verify permit is released cleanly.
    req1_task.abort();
    gate_release.notify_waiters();

    // Give the server a brief tick to finish or unwind request #1 so semaphore permit is free.
    let mut created_after_abort = None;
    for _ in 0..40 {
        let body3 = build_multipart_body(
            "----tcpbusy3",
            vec![
                ("net_udt_base", None, b"10000000"),
                ("file", Some("after-abort.png"), &png),
            ],
        );
        let resp3 = http
            .post(format!("{base_url}/api/drops"))
            .header("content-type", "multipart/form-data; boundary=----tcpbusy3")
            .body(body3)
            .send()
            .await
            .unwrap();
        if resp3.status() == reqwest::StatusCode::CREATED {
            created_after_abort = Some(resp3.json::<Value>().await.unwrap());
            break;
        }
        assert_eq!(resp3.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let created = created_after_abort.expect("semaphore permit must be released after request #1");
    assert!(!created["drop_id"].as_str().unwrap_or("").is_empty());

    api_handle.abort();
    rpc_handle.abort();
}

#[tokio::test(start_paused = true)]
async fn execute_reverse_rebalance_deadline_recovers_if_final_get_payment_succeeds() {
    let temp = TempDirGuard::new("story23_rebal_deadline");
    let cancel_count = Arc::new(Mutex::new(0usize));
    let succeed_after_cancel = Arc::new(Mutex::new(true));

    let seller_cancel = Arc::clone(&cancel_count);
    let seller_succeed = Arc::clone(&succeed_after_cancel);
    let seller_app = Router::new().route(
        "/",
        post(move |Json(req): Json<Value>| {
            let cancel_count = Arc::clone(&seller_cancel);
            let succeed_flag = Arc::clone(&seller_succeed);
            async move {
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned().unwrap_or(json!(1));
                let result = match method {
                    "list_channels" => json!({
                        "channels": [{
                            "channel_id": "0xch_seller",
                            "state": "ChannelReady",
                            "local_balance": "0x100",
                            "remote_balance": "0x200",
                            "pending_tlcs": [],
                            "funding_udt_type_script": {
                                "code_hash": "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                                "hash_type": "type",
                                "args": "0x1234"
                            }
                        }]
                    }),
                    "send_payment" => json!({ "status": "Inflight", "fee": "0x3a98" }),
                    "get_payment" => {
                        let cancelled = *cancel_count.lock().unwrap() > 0;
                        let recover = *succeed_flag.lock().unwrap();
                        if cancelled && recover {
                            json!({ "status": "Success", "fee": "0x3a98" })
                        } else {
                            json!({ "status": "Inflight", "fee": "0x3a98" })
                        }
                    }
                    _ => json!({}),
                };
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }
        }),
    );

    let buyer_cancel = Arc::clone(&cancel_count);
    let buyer_app = Router::new().route(
        "/",
        post(move |Json(req): Json<Value>| {
            let cancel_count = Arc::clone(&buyer_cancel);
            async move {
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned().unwrap_or(json!(1));
                let result = match method {
                    "list_channels" => json!({
                        "channels": [{
                            "channel_id": "0xch_ready_udt",
                            "state": "ChannelReady",
                            "local_balance": "0x100",
                            "remote_balance": "0x999",
                            "udt_type_script": {
                                "code_hash": "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                                "hash_type": "type",
                                "args": "0x1234"
                            }
                        }]
                    }),
                    "new_invoice" => json!({ "invoice_address": "fib1rebalance01" }),
                    "cancel_invoice" => {
                        *cancel_count.lock().unwrap() += 1;
                        Value::Null
                    }
                    _ => json!({}),
                };
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }
        }),
    );

    let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seller_addr = seller_listener.local_addr().unwrap();
    let seller_handle = tokio::spawn(async move {
        let _ = axum::serve(seller_listener, seller_app).await;
    });

    let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let buyer_addr = buyer_listener.local_addr().unwrap();
    let buyer_handle = tokio::spawn(async move {
        let _ = axum::serve(buyer_listener, buyer_app).await;
    });

    let cfg = build_test_config(
        temp.path(),
        &format!("http://{buyer_addr}"),
        &format!("http://{seller_addr}"),
        &format!("http://{seller_addr}"),
        &[],
    );
    let client = FnnRpcClient::from_app_config(&cfg).unwrap();

    // Case 1: payment hits Success right as deadline cancel executes -> returns Ok(()).
    client.execute_reverse_rebalance(1_000_000).await.unwrap();
    assert_eq!(*cancel_count.lock().unwrap(), 1);

    // Case 2: payment remains Inflight even after deadline cancel -> returns Err(UpstreamRpc).
    *cancel_count.lock().unwrap() = 0;
    *succeed_after_cancel.lock().unwrap() = false;
    assert!(matches!(
        client.execute_reverse_rebalance(1_000_000).await,
        Err(DomainError::UpstreamRpc(_))
    ));
    assert_eq!(*cancel_count.lock().unwrap(), 1);

    seller_handle.abort();
    buyer_handle.abort();
}
