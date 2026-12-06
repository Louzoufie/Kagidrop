use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, Query, State as AxumState};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use ed25519_dalek::SigningKey;
use sqlx::Row;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, watch};
use tower::ServiceExt;
use zeroize::Zeroizing;

use kagidrop_api::adapters::http::build_router_with_storage;
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::logging::redact_sensitive_text;
use kagidrop_api::adapters::r2_store::{R2BlobStore, R2Config};
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{
    AppConfig, ConfigError, DEFAULT_DATABASE_URL, DEFAULT_LOCAL_STORAGE_DIR,
    EXAMPLE_R2_ACCESS_KEY_ID, EXAMPLE_R2_SECRET_ACCESS_KEY,
};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, DropRecord, DropStatus, HoldInvoiceCreated, HoldInvoiceParams, InvoiceState,
    NodeHealth, PaymentResult, StorageBackend, StoredBlobRef,
};
use kagidrop_api::domain::ports::{
    BlobStore, BlobStream, CounterDelta, DropRepository, FiberGateway, PreimageVault,
};
use kagidrop_api::workers::ttl_sweeper::TtlSweeper;

const TEST_SEED_HEX: &str = "0101010101010101010101010101010101010101010101010101010101010101";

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

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn expected_pubkey_hex() -> String {
    let key = SigningKey::from_bytes(&[0x01; 32]);
    hex::encode(key.verifying_key().to_bytes())
}

fn base_test_env(
    storage_backend: &str,
    blob_ttl_secs: u64,
    local_dir: &std::path::Path,
    db_path: &std::path::Path,
) -> HashMap<String, String> {
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    HashMap::from([
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            TEST_SEED_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            expected_pubkey_hex(),
        ),
        ("STORAGE_BACKEND".to_string(), storage_backend.to_string()),
        ("BLOB_TTL_SECS".to_string(), blob_ttl_secs.to_string()),
        (
            "LOCAL_STORAGE_DIR".to_string(),
            local_dir.to_string_lossy().to_string(),
        ),
        ("DATABASE_URL".to_string(), db_url),
        ("R2_BUCKET".to_string(), "kagidrop-test".to_string()),
        (
            "R2_ENDPOINT".to_string(),
            "https://example.r2.cloudflarestorage.com".to_string(),
        ),
        (
            "R2_PUBLIC_ORIGIN".to_string(),
            "https://blobs.demo.kagidrop.app".to_string(),
        ),
        (
            "R2_ACCESS_KEY_ID".to_string(),
            "r2_key_id_secret_test".to_string(),
        ),
        (
            "R2_SECRET_ACCESS_KEY".to_string(),
            "r2_secret_access_test_value".to_string(),
        ),
    ])
}

fn sample_drop_record(
    drop_id: DropId,
    status: DropStatus,
    payment_hash_byte: u8,
    preview_content_type: &str,
    created_at: i64,
    expiry_unix: i64,
) -> DropRecord {
    let ext = match preview_content_type {
        "image/webp" => "webp",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "application/json" => "json",
        _ => "bin",
    };
    let preview_object_key = format!("drops/{drop_id}/preview.{ext}");
    let ciphertext_object_key = format!("drops/{drop_id}/ciphertext.bin");
    DropRecord {
        drop_id,
        is_demo: false,
        status,
        payment_hash: hex::encode([payment_hash_byte; 32]),
        hold_invoice: "fib1qtestinvoice000000".to_string(),
        seller_token_hash: hex::encode([0x44; 32]),
        net_udt_base: "10000000".to_string(),
        fee_base: "150000".to_string(),
        buyer_total_base: "10150000".to_string(),
        manifest_json: r#"{"version":"1.0"}"#.to_string(),
        preview_object_key,
        preview_content_type: preview_content_type.to_string(),
        ciphertext_object_key,
        settled_preimage_hex: None,
        expiry_unix,
        created_at,
        updated_at: created_at,
    }
}

async fn read_stream_to_vec(mut reader: kagidrop_api::domain::ports::BlobReader) -> Vec<u8> {
    let mut out = Vec::new();
    reader.read_to_end(&mut out).await.unwrap();
    out
}

#[derive(Default)]
struct InMemoryVault {
    keys: RwLock<HashMap<DropId, Zeroizing<[u8; 32]>>>,
    withhold: RwLock<HashMap<DropId, bool>>,
}

#[async_trait]
impl PreimageVault for InMemoryVault {
    async fn insert(&self, drop_id: &DropId, preimage: Zeroizing<[u8; 32]>) {
        self.keys.write().await.insert(drop_id.clone(), preimage);
    }

    async fn get(&self, drop_id: &DropId) -> Option<Zeroizing<[u8; 32]>> {
        self.keys.read().await.get(drop_id).cloned()
    }

    async fn remove(&self, drop_id: &DropId) {
        self.keys.write().await.remove(drop_id);
        self.withhold.write().await.remove(drop_id);
    }

    async fn set_withhold_settle(&self, drop_id: &DropId, withhold: bool) {
        self.withhold.write().await.insert(drop_id.clone(), withhold);
    }

    async fn is_withhold_settle(&self, drop_id: &DropId) -> bool {
        *self.withhold.read().await.get(drop_id).unwrap_or(&false)
    }
}

struct MockStoredObject {
    bytes: Vec<u8>,
    content_type: String,
    cache_control: Option<String>,
}

type MockObjectMap = Arc<Mutex<BTreeMap<String, MockStoredObject>>>;

#[derive(Clone, Default)]
struct MockS3State {
    objects: MockObjectMap,
    batch_delete_called: Arc<Mutex<bool>>,
    unexpected_checksum_headers: Arc<Mutex<Vec<String>>>,
    force_truncated_without_token: Arc<Mutex<bool>>,
}

async fn spawn_mock_s3() -> (String, MockS3State, tokio::task::JoinHandle<()>) {
    let state = MockS3State::default();
    let app = Router::new()
        .route(
            "/{bucket}",
            get(mock_s3_list).post(mock_s3_batch_delete_forbidden),
        )
        .route(
            "/{bucket}/",
            get(mock_s3_list).post(mock_s3_batch_delete_forbidden),
        )
        .route(
            "/{bucket}/{*key}",
            get(mock_s3_get).put(mock_s3_put).delete(mock_s3_delete),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{addr}"), state, handle)
}

fn record_unexpected_checksum_headers(headers: &HeaderMap, state: &MockS3State) {
    let mut bad = state.unexpected_checksum_headers.lock().unwrap();
    for (name, _) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if lower == "x-amz-sdk-checksum-algorithm"
            || (lower.starts_with("x-amz-checksum-") && lower != "x-amz-checksum-mode")
        {
            bad.push(lower);
        }
    }
}

async fn mock_s3_batch_delete_forbidden(AxumState(state): AxumState<MockS3State>) -> StatusCode {
    *state.batch_delete_called.lock().unwrap() = true;
    StatusCode::BAD_REQUEST
}

async fn mock_s3_put(
    AxumState(state): AxumState<MockS3State>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record_unexpected_checksum_headers(&headers, &state);
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let cache_control = headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    state.objects.lock().unwrap().insert(
        format!("{bucket}/{key}"),
        MockStoredObject {
            bytes: body.to_vec(),
            content_type: ct,
            cache_control,
        },
    );
    (
        StatusCode::OK,
        [(header::ETAG, HeaderValue::from_static("\"mock-etag-1\""))],
    )
        .into_response()
}

async fn mock_s3_get(
    AxumState(state): AxumState<MockS3State>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    record_unexpected_checksum_headers(&headers, &state);
    let full = format!("{bucket}/{key}");
    let guard = state.objects.lock().unwrap();
    if let Some(obj) = guard.get(&full) {
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&obj.content_type).unwrap(),
        );
        resp_headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&obj.bytes.len().to_string()).unwrap(),
        );
        (StatusCode::OK, resp_headers, obj.bytes.clone()).into_response()
    } else {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>"#;
        (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"))],
            xml,
        )
            .into_response()
    }
}

async fn mock_s3_delete(
    AxumState(state): AxumState<MockS3State>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> StatusCode {
    record_unexpected_checksum_headers(&headers, &state);
    state
        .objects
        .lock()
        .unwrap()
        .remove(&format!("{bucket}/{key}"));
    StatusCode::NO_CONTENT
}

async fn mock_s3_list(
    AxumState(state): AxumState<MockS3State>,
    AxumPath(bucket): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let cursor = params.get("continuation-token").map(String::as_str);

    if *state.force_truncated_without_token.lock().unwrap() {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>{bucket}</Name><Prefix>{prefix}</Prefix><IsTruncated>true</IsTruncated></ListBucketResult>"#
        );
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"))],
            xml,
        )
            .into_response();
    }

    let bucket_prefix = format!("{bucket}/");
    let matching: Vec<String> = state
        .objects
        .lock()
        .unwrap()
        .keys()
        .filter_map(|full_key| {
            let key = full_key.strip_prefix(&bucket_prefix)?;
            (key.starts_with(&prefix) && cursor.is_none_or(|last| key > last))
                .then(|| key.to_string())
        })
        .collect();

    // Paginate 1 key per page using lexicographic cursor so deletions mid-listing stay S3-faithful.
    let page_items: Vec<String> = matching.iter().take(1).cloned().collect();
    let is_truncated = matching.len() > page_items.len();

    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">"#,
    );
    xml.push_str(&format!("<Name>{bucket}</Name><Prefix>{prefix}</Prefix>"));
    xml.push_str(&format!("<IsTruncated>{is_truncated}</IsTruncated>"));
    if is_truncated && let Some(last_key) = page_items.last() {
        xml.push_str(&format!(
            "<NextContinuationToken>{last_key}</NextContinuationToken>"
        ));
    }
    for key in page_items {
        xml.push_str(&format!("<Contents><Key>{key}</Key></Contents>"));
    }
    xml.push_str("</ListBucketResult>");

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"))],
        xml,
    )
        .into_response()
}

struct FailingOnceBlobStore {
    inner: Arc<LocalBlobStore>,
    fail_once_ids: Mutex<HashSet<DropId>>,
}

impl FailingOnceBlobStore {
    fn new(inner: Arc<LocalBlobStore>, fail_once_ids: Vec<DropId>) -> Self {
        Self {
            inner,
            fail_once_ids: Mutex::new(fail_once_ids.into_iter().collect()),
        }
    }
}

#[async_trait]
impl BlobStore for FailingOnceBlobStore {
    async fn put_ciphertext(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError> {
        self.inner.put_ciphertext(drop_id, bytes).await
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
        self.inner
            .open_preview(drop_id, object_key, content_type)
            .await
    }

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError> {
        self.inner.open_ciphertext(drop_id, object_key).await
    }

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError> {
        if self.fail_once_ids.lock().unwrap().remove(drop_id) {
            return Err(DomainError::Storage(format!(
                "simulated transient IO failure for {drop_id}"
            )));
        }
        self.inner.delete_drop_blobs(drop_id).await
    }

    fn public_preview_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_preview_url(drop_id, object_key)
    }

    fn public_ciphertext_url(&self, drop_id: &DropId, object_key: &str) -> String {
        self.inner.public_ciphertext_url(drop_id, object_key)
    }
}

#[test]
fn r2_config_enforces_when_required_checksums_timeouts_and_redacts_secrets() {
    let tmp = TempDirGuard::new("r2_cfg");
    let env = base_test_env(
        "r2",
        604_800,
        &tmp.path().join("blobs"),
        &tmp.path().join("db.sqlite"),
    );
    let app_cfg = AppConfig::from_map(&env).expect("R2 AppConfig should load");

    let app_debug = format!("{app_cfg:?}");
    assert!(!app_debug.contains("r2_key_id_secret_test"));
    assert!(!app_debug.contains("r2_secret_access_test_value"));
    assert!(app_debug.contains("[REDACTED]"));

    let r2_cfg = R2Config::new(
        " kagidrop-prod ",
        " https://example.r2.cloudflarestorage.com/ ",
        " https://blobs.demo.kagidrop.app/ ",
        " key-123 ",
        " secret-456 ",
    );
    let r2_debug = format!("{r2_cfg:?}");
    assert!(!r2_debug.contains("key-123"));
    assert!(!r2_debug.contains("secret-456"));
    assert!(r2_debug.contains("[REDACTED]"));

    let store = R2BlobStore::from_app_config(&app_cfg).expect("R2BlobStore should initialize");
    assert_eq!(
        store.s3_config().request_checksum_calculation(),
        Some(&RequestChecksumCalculation::WhenRequired)
    );
    assert_eq!(
        store.s3_config().response_checksum_validation(),
        Some(&ResponseChecksumValidation::WhenRequired)
    );
    let timeouts = store
        .s3_config()
        .timeout_config()
        .expect("R2 timeout config must be set");
    assert_eq!(timeouts.connect_timeout(), Some(Duration::from_secs(5)));
    assert_eq!(timeouts.read_timeout(), Some(Duration::from_secs(30)));
    assert_eq!(
        timeouts.operation_timeout(),
        Some(Duration::from_secs(120))
    );

    // Direct constructor trims whitespace and validates endpoint/public_origin URLs
    let trimmed_store = R2BlobStore::new(r2_cfg).expect("trimmed R2Config should initialize");
    let drop_id = DropId::new();
    assert_eq!(
        trimmed_store.public_preview_url(&drop_id, &format!("drops/{drop_id}/preview.webp")),
        format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/preview.webp")
    );
    assert_eq!(
        trimmed_store.public_ciphertext_url(&drop_id, &format!("drops/{drop_id}/ciphertext.bin")),
        format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/ciphertext.bin")
    );

    // Fail-closed URL builders never reflect invalid/cross-drop/traversal keys
    let other_id = DropId::new();
    let bad_pv_url = trimmed_store.public_preview_url(&drop_id, "../etc/passwd");
    assert!(!bad_pv_url.contains(".."));
    assert!(bad_pv_url.starts_with(&format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/")));

    let bad_ct_url =
        trimmed_store.public_ciphertext_url(&drop_id, &format!("drops/{other_id}/ciphertext.bin"));
    assert!(!bad_ct_url.contains(other_id.as_str()));
    assert_eq!(
        bad_ct_url,
        format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/ciphertext.bin")
    );

    // Invalid endpoint/origin URLs rejected in direct constructor
    assert!(matches!(
        R2BlobStore::new(R2Config::new(
            "bucket",
            "ftp://bad.endpoint",
            "https://blobs.demo.kagidrop.app",
            "ak",
            "sk",
        )),
        Err(DomainError::Storage(_))
    ));
    assert!(matches!(
        R2BlobStore::new(R2Config::new(
            "bucket",
            "https://example.r2.cloudflarestorage.com",
            "https://blobs.demo.kagidrop.app?x=1",
            "ak",
            "sk",
        )),
        Err(DomainError::Storage(_))
    ));

    // Missing R2 credentials fail cleanly when constructing R2BlobStore
    let mut env_no_creds = env;
    env_no_creds.remove("R2_ACCESS_KEY_ID");
    env_no_creds.remove("R2_SECRET_ACCESS_KEY");
    let cfg_no_creds = AppConfig::from_map(&env_no_creds).unwrap();
    assert!(matches!(
        R2BlobStore::from_app_config(&cfg_no_creds),
        Err(DomainError::Storage(_))
    ));
}

#[tokio::test]
async fn r2_store_uploads_streams_maps_404_and_deletes_paginated_objects() {
    let (endpoint, mock_state, server_handle) = spawn_mock_s3().await;
    let store = R2BlobStore::new(R2Config::new(
        "kagidrop-dev",
        &endpoint,
        "https://blobs.demo.kagidrop.app",
        "test-ak",
        "test-sk",
    ))
    .unwrap();

    let drop_id = DropId::new();
    let other_drop_id = DropId::new();

    // Seed an unrelated drop to prove delete_drop_blobs scopes strictly to drops/<drop_id>/
    let other_ct = store
        .put_ciphertext(&other_drop_id, b"keep-me".to_vec())
        .await
        .unwrap();

    let ct_bytes = vec![0xAB; 4096];
    let ct_ref = store
        .put_ciphertext(&drop_id, ct_bytes.clone())
        .await
        .expect("put_ciphertext should succeed");
    assert_eq!(ct_ref.object_key, format!("drops/{drop_id}/ciphertext.bin"));
    assert_eq!(
        ct_ref.public_url,
        format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/ciphertext.bin")
    );
    assert_eq!(ct_ref.content_type, "application/octet-stream");

    {
        let objects = mock_state.objects.lock().unwrap();
        let stored_ct = objects
            .get(&format!("kagidrop-dev/{}", ct_ref.object_key))
            .expect("ciphertext stored in mock S3");
        assert_eq!(stored_ct.content_type, "application/octet-stream");
        assert_eq!(stored_ct.cache_control.as_deref(), Some("no-store"));
    }

    for (mime, ext) in [
        ("image/webp", "webp"),
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("application/json", "json"),
    ] {
        let preview_bytes = format!("preview-{ext}").into_bytes();
        let pv_ref = store
            .put_preview(&drop_id, preview_bytes.clone(), mime)
            .await
            .unwrap();
        assert_eq!(pv_ref.object_key, format!("drops/{drop_id}/preview.{ext}"));
        assert_eq!(pv_ref.content_type, mime);
        assert_eq!(
            pv_ref.public_url,
            format!("https://blobs.demo.kagidrop.app/drops/{drop_id}/preview.{ext}")
        );

        {
            let objects = mock_state.objects.lock().unwrap();
            let stored_pv = objects
                .get(&format!("kagidrop-dev/{}", pv_ref.object_key))
                .expect("preview stored in mock S3");
            assert_eq!(stored_pv.content_type, mime);
            assert_eq!(stored_pv.cache_control.as_deref(), Some("no-store"));
        }

        let stream = store
            .open_preview(&drop_id, &pv_ref.object_key, mime)
            .await
            .unwrap();
        assert_eq!(stream.content_type, mime);
        assert_eq!(read_stream_to_vec(stream.reader).await, preview_bytes);
    }

    // Mismatched preview key extension vs content_type must fail
    assert!(matches!(
        store
            .open_preview(
                &drop_id,
                &format!("drops/{drop_id}/preview.webp"),
                "image/png"
            )
            .await,
        Err(DomainError::InvalidInput(_))
    ));
    assert!(matches!(
        store
            .put_preview(&drop_id, b"<svg/>".to_vec(), "image/svg+xml")
            .await,
        Err(DomainError::InvalidInput(_))
    ));

    let ct_stream = store
        .open_ciphertext(&drop_id, &ct_ref.object_key)
        .await
        .unwrap();
    assert_eq!(ct_stream.content_length, Some(ct_bytes.len() as u64));
    assert_eq!(read_stream_to_vec(ct_stream.reader).await, ct_bytes);

    let missing_id = DropId::new();
    assert!(matches!(
        store
            .open_ciphertext(&missing_id, &format!("drops/{missing_id}/ciphertext.bin"))
            .await,
        Err(DomainError::NotFound(_))
    ));

    // Delete only drop_id's objects across multi-page list_objects_v2
    store.delete_drop_blobs(&drop_id).await.unwrap();
    assert!(!*mock_state.batch_delete_called.lock().unwrap());
    assert!(
        mock_state.unexpected_checksum_headers.lock().unwrap().is_empty(),
        "WhenRequired must not send unsolicited checksum headers: {:?}",
        *mock_state.unexpected_checksum_headers.lock().unwrap()
    );
    {
        let objects = mock_state.objects.lock().unwrap();
        assert_eq!(objects.len(), 1);
        assert!(objects.contains_key(&format!("kagidrop-dev/{}", other_ct.object_key)));
    }

    // Truncated listing without continuation token must fail loudly
    *mock_state.force_truncated_without_token.lock().unwrap() = true;
    assert!(matches!(
        store.delete_drop_blobs(&other_drop_id).await,
        Err(DomainError::Storage(_))
    ));

    server_handle.abort();
}

#[tokio::test]
async fn local_store_and_cut1_http_routes_stream_64kb_enforce_mime_and_ttl_404() {
    let tmp = TempDirGuard::new("local_http");
    let blobs_dir = tmp.path().join("blobs");
    let db_path = tmp.path().join("sqlite").join("kagidrop.db");
    let env = base_test_env("local", 10, &blobs_dir, &db_path);
    let config = Arc::new(AppConfig::from_map(&env).unwrap());

    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let db_repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());

    let drop_id = DropId::new();
    // > 256 KiB payload so ReaderStream (64 KiB chunks) spans multiple chunks
    let ct_payload: Vec<u8> = (0..307_200usize).map(|i| (i % 251) as u8).collect();
    let ct_ref = local_store
        .put_ciphertext(&drop_id, ct_payload.clone())
        .await
        .unwrap();
    assert_eq!(
        ct_ref.public_url,
        format!("/api/drops/{}/ciphertext", drop_id.as_str())
    );

    // Ensure traversal, Windows drive-colon, non-canonical .tmp, and cross-drop keys are rejected
    for bad_key in [
        format!("drops/{}/../escape", drop_id.as_str()),
        format!("drops/{}/C:escape", drop_id.as_str()),
        format!("drops/{}/.tmp-1-0", drop_id.as_str()),
        format!("drops/{}/sub/ciphertext.bin", drop_id.as_str()),
        format!("drops/{}/a\\b", drop_id.as_str()),
        format!("drops/{}/\0evil", drop_id.as_str()),
        "drops/kd_01J00000000000000000000000/ciphertext.bin".to_string(),
    ] {
        assert!(
            matches!(
                local_store.open_ciphertext(&drop_id, &bad_key).await,
                Err(DomainError::InvalidInput(_))
            ),
            "expected InvalidInput for '{bad_key}'"
        );
    }
    assert!(matches!(
        local_store
            .put_preview(&drop_id, b"bad".to_vec(), "text/html")
            .await,
        Err(DomainError::InvalidInput(_))
    ));

    // Verify all 4 explicit preview Content-Types via direct LocalBlobStore::open_preview and HTTP
    let now = now_unix();
    let router =
        build_router_with_storage(Arc::clone(&config), local_store.clone(), db_repo.clone());

    for (idx, mime) in [
        "image/webp",
        "image/png",
        "image/jpeg",
        "application/json",
    ]
    .iter()
    .enumerate()
    {
        let id = if idx == 0 {
            drop_id.clone()
        } else {
            DropId::new()
        };
        let preview_bytes = format!(r#"{{"idx":{idx}}}"#).into_bytes();
        let pv_ref = local_store
            .put_preview(&id, preview_bytes.clone(), mime)
            .await
            .unwrap();
        assert_eq!(pv_ref.public_url, format!("/api/drops/{id}/preview"));

        // Direct open_preview check
        let direct_stream = local_store
            .open_preview(&id, &pv_ref.object_key, mime)
            .await
            .unwrap();
        assert_eq!(direct_stream.content_type, *mime);
        assert_eq!(
            read_stream_to_vec(direct_stream.reader).await,
            preview_bytes
        );

        if idx != 0 {
            local_store
                .put_ciphertext(&id, b"small-ct".to_vec())
                .await
                .unwrap();
        }

        let record = sample_drop_record(
            id.clone(),
            DropStatus::Pending,
            (idx + 1) as u8,
            mime,
            now - 2,
            now + 3600,
        );
        db_repo.insert_drop(&record).await.unwrap();

        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{id}/preview"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(*mime)
        );
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), preview_bytes.as_slice());
    }

    // Verify large ciphertext streaming + full security/cache/disposition headers
    let ct_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{drop_id}/ciphertext"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ct_resp.status(), StatusCode::OK);
    assert_eq!(
        ct_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        ct_resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("307200")
    );
    assert_eq!(
        ct_resp
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        ct_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        ct_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"{drop_id}.enc\"").as_str())
    );
    let streamed_ct = axum::body::to_bytes(ct_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(streamed_ct.as_ref(), ct_payload.as_slice());

    // Unexpired SQLite drop whose files are missing on disk must return HTTP 404 (not 502)
    let missing_blob_id = DropId::new();
    db_repo
        .insert_drop(&sample_drop_record(
            missing_blob_id.clone(),
            DropStatus::Pending,
            0x66,
            "image/webp",
            now - 1,
            now + 3600,
        ))
        .await
        .unwrap();
    for path in [
        format!("/api/drops/{missing_blob_id}/preview"),
        format!("/api/drops/{missing_blob_id}/ciphertext"),
    ] {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    // Corrupt persisted metadata in SQLite must map to 500 INTERNAL_ERROR (never 400 INVALID_INPUT)
    let corrupt_id = DropId::new();
    let corrupt_rec = sample_drop_record(
        corrupt_id.clone(),
        DropStatus::Pending,
        0x68,
        "text/html",
        now - 1,
        now + 3600,
    );
    db_repo.insert_drop(&corrupt_rec).await.unwrap();
    let corrupt_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{corrupt_id}/preview"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(corrupt_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // Expired drop (now_unix >= created_at + BLOB_TTL_SECS) must return HTTP 404
    let expired_id = DropId::new();
    let _exp_pv = local_store
        .put_preview(&expired_id, b"expired-pv".to_vec(), "image/png")
        .await
        .unwrap();
    let _exp_ct = local_store
        .put_ciphertext(&expired_id, b"expired-ct".to_vec())
        .await
        .unwrap();
    db_repo
        .insert_drop(&sample_drop_record(
            expired_id.clone(),
            DropStatus::Pending,
            0x77,
            "image/png",
            now - 10, // created_at + BLOB_TTL_SECS(10) <= now
            now + 3600,
        ))
        .await
        .unwrap();

    for path in [
        format!("/api/drops/{expired_id}/preview"),
        format!("/api/drops/{expired_id}/ciphertext"),
        format!("/api/drops/{}/preview", DropId::new()),
        "/api/drops/not-a-valid-drop-id/preview".to_string(),
    ] {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    // When STORAGE_BACKEND=r2, Cut #1 local streaming routes must return 404
    let r2_env = base_test_env("r2", 10, &blobs_dir, &db_path);
    let r2_cfg = Arc::new(AppConfig::from_map(&r2_env).unwrap());
    let r2_router = build_router_with_storage(r2_cfg, local_store.clone(), db_repo);
    let r2_resp = r2_router
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{drop_id}/preview"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2_resp.status(), StatusCode::NOT_FOUND);

    // Ensure no leftover .tmp files exist in drop directory
    let drop_dir = blobs_dir.join("drops").join(drop_id.as_str());
    for entry in std::fs::read_dir(drop_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(!name.starts_with(".tmp-"), "leftover temp file: {name}");
    }
}

#[tokio::test]
async fn sqlite_wal_pragmas_schema_indexes_and_cas_repository() {
    let tmp = TempDirGuard::new("sqlite_repo");
    let db_path = tmp.path().join("nested").join("kagidrop.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));

    let repo = SqliteDropRepository::connect(&db_url)
        .await
        .expect("SQLite repository should initialize and migrate");

    // Verify required WAL PRAGMAs
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
        .fetch_one(repo.pool())
        .await
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous;")
        .fetch_one(repo.pool())
        .await
        .unwrap();
    assert_eq!(synchronous, 1, "PRAGMA synchronous=NORMAL corresponds to 1");

    let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout;")
        .fetch_one(repo.pool())
        .await
        .unwrap();
    assert_eq!(busy_timeout, 5_000);

    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys;")
        .fetch_one(repo.pool())
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1);

    // Verify exact 17 columns on `drops` and absence of any `#s` or unrevealed `K` columns
    let col_rows = sqlx::query("PRAGMA table_info(drops);")
        .fetch_all(repo.pool())
        .await
        .unwrap();
    let col_names: Vec<String> = col_rows
        .iter()
        .map(|row| row.get::<String, _>("name"))
        .collect();
    assert_eq!(
        col_names,
        vec![
            "drop_id",
            "is_demo",
            "status",
            "payment_hash",
            "hold_invoice",
            "seller_token_hash",
            "net_udt_base",
            "fee_base",
            "buyer_total_base",
            "manifest_json",
            "preview_object_key",
            "preview_content_type",
            "ciphertext_object_key",
            "settled_preimage_hex",
            "expiry_unix",
            "created_at",
            "updated_at",
        ]
    );
    for col in &col_names {
        let lower = col.to_ascii_lowercase();
        assert!(!lower.contains("salt") && !lower.contains("preimage_k"));
    }

    // Verify required indexes exist
    let index_rows =
        sqlx::query("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'drops'")
            .fetch_all(repo.pool())
            .await
            .unwrap();
    let index_names: Vec<String> = index_rows
        .iter()
        .map(|r| r.get::<String, _>("name"))
        .collect();
    assert!(index_names.contains(&"idx_drops_active".to_string()));
    assert!(index_names.contains(&"idx_drops_created_ttl".to_string()));

    // Verify CHECK constraint rejects invalid status
    let bad_status_res = sqlx::query(
        "INSERT INTO drops (
            drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
            net_udt_base, fee_base, buyer_total_base, manifest_json,
            preview_object_key, preview_content_type, ciphertext_object_key,
            settled_preimage_hex, expiry_unix, created_at, updated_at
        ) VALUES ('kd_01BAD', 0, 'Bogus', 'aa', 'fib1', 'bb', '100', '2', '102', '{}', 'p', 'image/png', 'c', NULL, 100, 100, 100)",
    )
    .execute(repo.pool())
    .await;
    assert!(bad_status_res.is_err());

    // Verify CRUD, conflict on duplicate payment_hash, CAS transitions, and reissue update
    let id1 = DropId::new();
    let rec1 = sample_drop_record(
        id1.clone(),
        DropStatus::Pending,
        0x11,
        "image/webp",
        1_700_000_000,
        1_700_086_400,
    );
    repo.insert_drop(&rec1).await.unwrap();

    let fetched = repo.get_drop(&id1).await.unwrap().unwrap();
    assert_eq!(fetched, rec1);

    let dup_hash = sample_drop_record(
        DropId::new(),
        DropStatus::Pending,
        0x11,
        "image/png",
        1_700_000_010,
        1_700_086_410,
    );
    assert!(matches!(
        repo.insert_drop(&dup_hash).await,
        Err(DomainError::Conflict(_))
    ));

    let id2 = DropId::new();
    let mut rec2 = sample_drop_record(
        id2.clone(),
        DropStatus::Settled,
        0x22,
        "application/json",
        1_700_000_020,
        1_700_086_420,
    );
    rec2.settled_preimage_hex = Some("aa".repeat(32));
    repo.insert_drop(&rec2).await.unwrap();

    let active = repo.list_active_drops().await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].drop_id, id1);

    let recent = repo.list_recent_drops(10).await.unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].drop_id, id2);

    // Empty expected_from must return Ok(false)
    assert!(
        !repo
            .cas_transition(
                &id1,
                &[],
                DropStatus::Held,
                None,
                CounterDelta::None,
                1_700_000_040,
            )
            .await
            .unwrap()
    );

    // CAS mismatch leaves status Pending
    assert!(
        !repo
            .cas_transition(
                &id1,
                &[DropStatus::Held],
                DropStatus::Settled,
                Some(&"bb".repeat(32)),
                CounterDelta::None,
                1_700_000_050,
            )
            .await
            .unwrap()
    );
    assert_eq!(
        repo.get_drop(&id1).await.unwrap().unwrap().status,
        DropStatus::Pending
    );

    // Valid CAS Pending -> Expired -> reissue back to Pending
    assert!(
        repo.cas_transition(
            &id1,
            &[DropStatus::Pending, DropStatus::Held],
            DropStatus::Expired,
            None,
            CounterDelta::None,
            1_700_000_060,
        )
        .await
        .unwrap()
    );
    assert!(
        repo.update_reissued_invoice(
            &id1,
            "fib1qreissued999",
            r#"{"version":"1.0","reissued":true}"#,
            1_700_172_800,
            1_700_000_070,
        )
        .await
        .unwrap()
    );
    let reissued = repo.get_drop(&id1).await.unwrap().unwrap();
    assert_eq!(reissued.status, DropStatus::Pending);
    assert_eq!(reissued.hold_invoice, "fib1qreissued999");

    // Reissue on non-Expired drop returns false
    assert!(
        !repo
            .update_reissued_invoice(&id1, "fib1qnope", "{}", 1_700_200_000, 1_700_000_080)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn sqlite_cas_settled_autorefund_and_rebalance_status_transactions() {
    let tmp = TempDirGuard::new("sqlite_telemetry_cas");
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let repo = SqliteDropRepository::connect(&db_url).await.unwrap();

    // Seed Story 3.2 telemetry_counters table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS telemetry_counters (
            id                       INTEGER PRIMARY KEY CHECK (id = 1),
            cumulative_lsp_fees_base TEXT NOT NULL DEFAULT '0',
            settled_drops_count      INTEGER NOT NULL DEFAULT 0,
            auto_refunds_count       INTEGER NOT NULL DEFAULT 0,
            last_rebalance_unix      INTEGER,
            last_rebalance_status    TEXT NOT NULL DEFAULT 'Idle',
            updated_at               INTEGER NOT NULL
        );",
    )
    .execute(repo.pool())
    .await
    .unwrap();
    sqlx::query("INSERT OR REPLACE INTO telemetry_counters (id, updated_at) VALUES (1, 1700000000);")
        .execute(repo.pool())
        .await
        .unwrap();

    let settled_drop = DropId::new();
    repo.insert_drop(&sample_drop_record(
        settled_drop.clone(),
        DropStatus::Pending,
        0x31,
        "image/png",
        1_700_000_000,
        1_700_086_400,
    ))
    .await
    .unwrap();

    assert!(
        repo.cas_transition(
            &settled_drop,
            &[DropStatus::Pending],
            DropStatus::Held,
            None,
            CounterDelta::None,
            1_700_000_010,
        )
        .await
        .unwrap()
    );

    let preimage_hex = "cc".repeat(32);
    assert!(
        repo.cas_transition(
            &settled_drop,
            &[DropStatus::Held],
            DropStatus::Settled,
            Some(&preimage_hex),
            CounterDelta::Settled {
                fee_base_delta: 150_000
            },
            1_700_000_020,
        )
        .await
        .unwrap()
    );

    let saved = repo.get_drop(&settled_drop).await.unwrap().unwrap();
    assert_eq!(saved.status, DropStatus::Settled);
    assert_eq!(saved.settled_preimage_hex.as_deref(), Some(preimage_hex.as_str()));

    // COALESCE preserves existing settled_preimage_hex when passing None
    assert!(
        repo.cas_transition(
            &settled_drop,
            &[DropStatus::Settled],
            DropStatus::Settled,
            None,
            CounterDelta::None,
            1_700_000_025,
        )
        .await
        .unwrap()
    );
    assert_eq!(
        repo.get_drop(&settled_drop)
            .await
            .unwrap()
            .unwrap()
            .settled_preimage_hex
            .as_deref(),
        Some(preimage_hex.as_str())
    );

    let refund_drop = DropId::new();
    repo.insert_drop(&sample_drop_record(
        refund_drop.clone(),
        DropStatus::Held,
        0x32,
        "image/webp",
        1_700_000_030,
        1_700_086_430,
    ))
    .await
    .unwrap();

    assert!(
        repo.cas_transition(
            &refund_drop,
            &[DropStatus::Held],
            DropStatus::Cancelled,
            None,
            CounterDelta::AutoRefund,
            1_700_000_040,
        )
        .await
        .unwrap()
    );

    repo.update_rebalance_status("Rebalanced", Some(1_700_000_500), 1_700_000_500)
        .await
        .unwrap();
    repo.update_rebalance_status("Idle", None, 1_700_000_600)
        .await
        .unwrap();

    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.cumulative_lsp_fees_base, "150000");
    assert_eq!(counters.settled_drops_count, 1);
    assert_eq!(counters.auto_refunds_count, 1);
    assert_eq!(counters.last_rebalance_unix, Some(1_700_000_500));
    assert_eq!(counters.last_rebalance_status, "Idle");
    assert_eq!(counters.updated_at, 1_700_000_600);

    // Deleting singleton row id=1 must make Settled, AutoRefund, and update_rebalance_status fail and roll back CAS
    sqlx::query("DELETE FROM telemetry_counters WHERE id = 1;")
        .execute(repo.pool())
        .await
        .unwrap();

    let rollback_drop = DropId::new();
    repo.insert_drop(&sample_drop_record(
        rollback_drop.clone(),
        DropStatus::Held,
        0x33,
        "image/jpeg",
        1_700_000_700,
        1_700_086_700,
    ))
    .await
    .unwrap();

    assert!(matches!(
        repo.cas_transition(
            &rollback_drop,
            &[DropStatus::Held],
            DropStatus::Settled,
            Some(&"dd".repeat(32)),
            CounterDelta::Settled { fee_base_delta: 10 },
            1_700_000_710,
        )
        .await,
        Err(DomainError::Internal(_))
    ));
    assert_eq!(
        repo.get_drop(&rollback_drop).await.unwrap().unwrap().status,
        DropStatus::Held
    );

    assert!(matches!(
        repo.cas_transition(
            &rollback_drop,
            &[DropStatus::Held],
            DropStatus::Cancelled,
            None,
            CounterDelta::AutoRefund,
            1_700_000_720,
        )
        .await,
        Err(DomainError::Internal(_))
    ));
    assert_eq!(
        repo.get_drop(&rollback_drop).await.unwrap().unwrap().status,
        DropStatus::Held
    );

    assert!(matches!(
        repo.update_rebalance_status("Broken", None, 1_700_000_730)
            .await,
        Err(DomainError::Internal(_))
    ));
}

#[tokio::test]
async fn ttl_sweeper_purges_expired_drops_local_blobs_and_vault_preserving_telemetry_table() {
    let tmp = TempDirGuard::new("ttl_sweeper");
    let blobs_dir = tmp.path().join("blobs");
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));

    let repo = Arc::new(SqliteDropRepository::connect(&db_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&blobs_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(InMemoryVault::default());

    // Create an independent non-drop `telemetry_counters` table to verify ttl_sweeper never touches it
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS telemetry_counters (
            id                       INTEGER PRIMARY KEY CHECK (id = 1),
            cumulative_lsp_fees_base TEXT NOT NULL DEFAULT '0',
            settled_drops_count      INTEGER NOT NULL DEFAULT 0,
            auto_refunds_count       INTEGER NOT NULL DEFAULT 0,
            last_rebalance_unix      INTEGER,
            last_rebalance_status    TEXT NOT NULL DEFAULT 'Idle',
            updated_at               INTEGER NOT NULL
        );",
    )
    .execute(repo.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT OR REPLACE INTO telemetry_counters (id, cumulative_lsp_fees_base, settled_drops_count, auto_refunds_count, last_rebalance_unix, last_rebalance_status, updated_at)
         VALUES (1, '450000', 3, 1, 1700000000, 'Healthy', 1700000000);",
    )
    .execute(repo.pool())
    .await
    .unwrap();

    let now = 2_000_000_000i64;
    let ttl_secs = 60u64;

    let id_boundary = DropId::new();
    let id_older = DropId::new();
    let id_active = DropId::new();

    for (id, hash_byte, created_at) in [
        (&id_boundary, 0xA1u8, now - 60), // exact boundary: created_at + 60 == now -> purge
        (&id_older, 0xA2u8, now - 120),   // older -> purge
        (&id_active, 0xA3u8, now - 59),   // 1s remaining -> keep
    ] {
        let _pv = local_store
            .put_preview(id, b"pv".to_vec(), "image/webp")
            .await
            .unwrap();
        let _ct = local_store
            .put_ciphertext(id, b"ct".to_vec())
            .await
            .unwrap();
        repo.insert_drop(&sample_drop_record(
            id.clone(),
            DropStatus::Settled,
            hash_byte,
            "image/webp",
            created_at,
            created_at + 3600,
        ))
        .await
        .unwrap();
    }

    vault.insert(&id_boundary, Zeroizing::new([0x11; 32])).await;
    vault.set_withhold_settle(&id_boundary, true).await;
    vault.insert(&id_active, Zeroizing::new([0x22; 32])).await;

    let sweeper = TtlSweeper::new(
        repo.clone(),
        local_store.clone(),
        StorageBackend::Local,
        ttl_secs,
    )
    .with_vault(vault.clone());
    assert_eq!(sweeper.sweep_interval(), Duration::from_secs(30));

    let report = sweeper.sweep_once(now).await.unwrap();
    assert_eq!(report.purged_drop_ids.len(), 2);
    assert!(report.purged_drop_ids.contains(&id_boundary));
    assert!(report.purged_drop_ids.contains(&id_older));
    assert_eq!(report.blobs_deleted, 2);
    assert_eq!(report.blob_delete_errors, 0);
    assert_eq!(report.vault_entries_purged, 2);

    assert!(repo.get_drop(&id_boundary).await.unwrap().is_none());
    assert!(repo.get_drop(&id_older).await.unwrap().is_none());
    assert!(repo.get_drop(&id_active).await.unwrap().is_some());

    assert!(!blobs_dir.join("drops").join(id_boundary.as_str()).exists());
    assert!(!blobs_dir.join("drops").join(id_older.as_str()).exists());
    assert!(blobs_dir.join("drops").join(id_active.as_str()).exists());

    assert!(vault.get(&id_boundary).await.is_none());
    assert!(!vault.is_withhold_settle(&id_boundary).await);
    assert!(vault.get(&id_active).await.is_some());

    // Verify telemetry_counters remained 100% intact across TTL sweep
    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.cumulative_lsp_fees_base, "450000");
    assert_eq!(counters.settled_drops_count, 3);
    assert_eq!(counters.auto_refunds_count, 1);

    // Under STORAGE_BACKEND=r2, ttl_sweeper purges SQLite + vault without touching local files
    let r2_drop = DropId::new();
    let _pv_r2 = local_store
        .put_preview(&r2_drop, b"pv".to_vec(), "image/png")
        .await
        .unwrap();
    let _ct_r2 = local_store
        .put_ciphertext(&r2_drop, b"ct".to_vec())
        .await
        .unwrap();
    repo.insert_drop(&sample_drop_record(
        r2_drop.clone(),
        DropStatus::Expired,
        0xB1,
        "image/png",
        now - 100,
        now - 10,
    ))
    .await
    .unwrap();
    vault.insert(&r2_drop, Zeroizing::new([0x33; 32])).await;

    let r2_sweeper = TtlSweeper::new(
        repo.clone(),
        local_store.clone(),
        StorageBackend::R2,
        ttl_secs,
    )
    .with_vault(vault.clone());
    assert_eq!(
        TtlSweeper::new(repo.clone(), local_store.clone(), StorageBackend::R2, 604_800)
            .sweep_interval(),
        Duration::from_secs(3_600)
    );
    let r2_report = r2_sweeper.sweep_once(now).await.unwrap();
    assert_eq!(r2_report.purged_drop_ids, vec![r2_drop.clone()]);
    assert_eq!(r2_report.blobs_deleted, 0);
    assert!(repo.get_drop(&r2_drop).await.unwrap().is_none());
    assert!(vault.get(&r2_drop).await.is_none());
    assert!(blobs_dir.join("drops").join(r2_drop.as_str()).exists());

    // Verify partial failure tolerance & transient blob-delete retry queue
    let fail_once_drop = DropId::new();
    let ok_drop = DropId::new();
    for (id, hash_byte) in [(&fail_once_drop, 0xD1u8), (&ok_drop, 0xD2u8)] {
        local_store
            .put_preview(id, b"pv".to_vec(), "image/webp")
            .await
            .unwrap();
        local_store
            .put_ciphertext(id, b"ct".to_vec())
            .await
            .unwrap();
        repo.insert_drop(&sample_drop_record(
            id.clone(),
            DropStatus::Settled,
            hash_byte,
            "image/webp",
            now - 100,
            now + 3600,
        ))
        .await
        .unwrap();
        vault.insert(id, Zeroizing::new([hash_byte; 32])).await;
    }

    let flaky_store = Arc::new(FailingOnceBlobStore::new(
        local_store.clone(),
        vec![fail_once_drop.clone()],
    ));
    let retry_sweeper = TtlSweeper::new(
        repo.clone(),
        flaky_store,
        StorageBackend::Local,
        ttl_secs,
    )
    .with_vault(vault.clone());

    let first_pass = retry_sweeper.sweep_once(now).await.unwrap();
    assert_eq!(first_pass.purged_drop_ids.len(), 2);
    assert_eq!(first_pass.blobs_deleted, 1);
    assert_eq!(first_pass.blob_delete_errors, 1);
    assert_eq!(first_pass.vault_entries_purged, 2);
    assert!(vault.get(&fail_once_drop).await.is_none());
    assert!(vault.get(&ok_drop).await.is_none());
    assert!(blobs_dir.join("drops").join(fail_once_drop.as_str()).exists());
    assert!(!blobs_dir.join("drops").join(ok_drop.as_str()).exists());

    // Next sweep retries the failed drop_id and deletes its local blobs
    let second_pass = retry_sweeper.sweep_once(now).await.unwrap();
    assert!(second_pass.purged_drop_ids.is_empty());
    assert_eq!(second_pass.blobs_deleted, 1);
    assert_eq!(second_pass.blob_delete_errors, 0);
    assert!(!blobs_dir.join("drops").join(fail_once_drop.as_str()).exists());

    // Verify spawned periodic TtlSweeper purges real-time expired drop and shuts down cleanly
    let real_now = now_unix();
    let live_expired = DropId::new();
    let _pv_live = local_store
        .put_preview(&live_expired, b"pv".to_vec(), "image/jpeg")
        .await
        .unwrap();
    let _ct_live = local_store
        .put_ciphertext(&live_expired, b"ct".to_vec())
        .await
        .unwrap();
    repo.insert_drop(&sample_drop_record(
        live_expired.clone(),
        DropStatus::Pending,
        0xC1,
        "image/jpeg",
        real_now - 120,
        real_now + 3600,
    ))
    .await
    .unwrap();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = TtlSweeper::new(repo.clone(), local_store.clone(), StorageBackend::Local, ttl_secs)
        .with_sweep_interval(Duration::from_millis(20))
        .spawn(shutdown_rx);

    tokio::time::sleep(Duration::from_millis(80)).await;
    let _ = shutdown_tx.send(true);
    handle.await.expect("TtlSweeper task should join cleanly");
    assert!(repo.get_drop(&live_expired).await.unwrap().is_none());

    // Verify TtlSweeper cancels active Pending/Held Hold Invoices via FiberGateway before DB/vault purge
    struct RecordingCancelGateway {
        cancelled_hashes: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl FiberGateway for RecordingCancelGateway {
        async fn seller_new_hold_invoice(&self, _: HoldInvoiceParams) -> Result<HoldInvoiceCreated, DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
        async fn seller_get_invoice(&self, _: &str) -> Result<InvoiceState, DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
        async fn seller_settle_invoice(&self, _: &str, _: &Zeroizing<[u8; 32]>) -> Result<(), DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
        async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
            self.cancelled_hashes
                .lock()
                .unwrap()
                .push(payment_hash_hex.to_string());
            Ok(())
        }
        async fn buyer_send_payment(&self, _: &str, _: u64, _: u64) -> Result<PaymentResult, DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
        async fn buyer_get_payment(&self, _: &str) -> Result<PaymentResult, DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            Vec::new()
        }
        async fn execute_reverse_rebalance(&self, _: u64) -> Result<(), DomainError> {
            Err(DomainError::NotImplemented("unused".to_string()))
        }
    }

    let cancelled_hashes = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(RecordingCancelGateway {
        cancelled_hashes: Arc::clone(&cancelled_hashes),
    });

    let active_pending = DropId::new();
    let active_held = DropId::new();
    let terminal_settled = DropId::new();
    let cancel_now = 1_750_000_000i64;
    for (id, status, byte) in [
        (&active_pending, DropStatus::Pending, 0xE1u8),
        (&active_held, DropStatus::Held, 0xE2u8),
        (&terminal_settled, DropStatus::Settled, 0xE3u8),
    ] {
        local_store.put_preview(id, b"pv".to_vec(), "image/png").await.unwrap();
        local_store.put_ciphertext(id, b"ct".to_vec()).await.unwrap();
        repo.insert_drop(&sample_drop_record(
            id.clone(),
            status,
            byte,
            "image/png",
            cancel_now - 120,
            cancel_now + 3600,
        ))
        .await
        .unwrap();
        vault.insert(id, Zeroizing::new([byte; 32])).await;
    }

    let gw_sweeper = TtlSweeper::new(repo.clone(), local_store.clone(), StorageBackend::Local, ttl_secs)
        .with_vault(vault.clone())
        .with_fiber_gateway(gateway);
    let gw_report = gw_sweeper.sweep_once(cancel_now).await.unwrap();
    assert_eq!(gw_report.purged_drop_ids.len(), 3);
    assert_eq!(gw_report.blobs_deleted, 3);
    assert_eq!(gw_report.vault_entries_purged, 3);
    let recorded_cancels = cancelled_hashes.lock().unwrap();
    assert_eq!(recorded_cancels.len(), 2);
    assert!(recorded_cancels.contains(&"e1".repeat(32)));
    assert!(recorded_cancels.contains(&"e2".repeat(32)));
    assert!(!recorded_cancels.contains(&"e3".repeat(32)));
}

#[test]
fn config_and_logging_validate_sqlite_urls_aws_fallbacks_env_and_r2_scrubbing() {
    let min_env = HashMap::from([
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            TEST_SEED_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            expected_pubkey_hex(),
        ),
    ]);
    let defaults = AppConfig::from_map(&min_env).unwrap();
    assert_eq!(defaults.database_url, DEFAULT_DATABASE_URL);
    assert_eq!(defaults.local_storage_dir, DEFAULT_LOCAL_STORAGE_DIR);
    assert_eq!(defaults.r2_access_key_id, None);
    assert_eq!(defaults.r2_secret_access_key, None);

    // AWS_* credential fallback
    let mut aws_fallback = min_env.clone();
    aws_fallback.insert("AWS_ACCESS_KEY_ID".to_string(), "aws_ak_123".to_string());
    aws_fallback.insert(
        "AWS_SECRET_ACCESS_KEY".to_string(),
        "aws_sk_456".to_string(),
    );
    let cfg_aws = AppConfig::from_map(&aws_fallback).unwrap();
    assert_eq!(
        cfg_aws.r2_access_key_id.as_deref().map(String::as_str),
        Some("aws_ak_123")
    );
    assert_eq!(
        cfg_aws.r2_secret_access_key.as_deref().map(String::as_str),
        Some("aws_sk_456")
    );

    // Invalid DATABASE_URL schemes and empty SQLite targets
    for bad_db in ["postgres://localhost/db", "sqlite:", "sqlite://"] {
        let mut bad = min_env.clone();
        bad.insert("DATABASE_URL".to_string(), bad_db.to_string());
        assert!(matches!(
            AppConfig::from_map(&bad),
            Err(ConfigError::Invalid {
                key: "DATABASE_URL",
                ..
            })
        ));
    }

    // In-memory SQLite URLs remain accepted
    for ok_db in ["sqlite::memory:", "sqlite://:memory:", "sqlite://?mode=memory"] {
        let mut ok = min_env.clone();
        ok.insert("DATABASE_URL".to_string(), ok_db.to_string());
        assert!(AppConfig::from_map(&ok).is_ok());
    }

    // Unrecognized KAGIDROP_ENV rejected
    let mut bad_env = min_env.clone();
    bad_env.insert("KAGIDROP_ENV".to_string(), "prod".to_string());
    assert!(matches!(
        AppConfig::from_map(&bad_env),
        Err(ConfigError::Invalid {
            key: "KAGIDROP_ENV",
            ..
        })
    ));

    // URL query/fragment rejected
    let mut bad_origin = min_env.clone();
    bad_origin.insert(
        "R2_PUBLIC_ORIGIN".to_string(),
        "https://blobs.demo.kagidrop.app?foo=bar".to_string(),
    );
    assert!(matches!(
        AppConfig::from_map(&bad_origin),
        Err(ConfigError::Invalid {
            key: "R2_PUBLIC_ORIGIN",
            ..
        })
    ));

    // Production mode rejects .env.example placeholder R2 credentials when provided
    let mut prod_placeholder_r2 = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "production".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            "02".repeat(32),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            hex::encode(SigningKey::from_bytes(&[0x02; 32]).verifying_key().to_bytes()),
        ),
        ("STORAGE_BACKEND".to_string(), "r2".to_string()),
        ("R2_BUCKET".to_string(), "kagidrop-prod".to_string()),
        (
            "R2_ENDPOINT".to_string(),
            "https://example.r2.cloudflarestorage.com".to_string(),
        ),
        (
            "R2_PUBLIC_ORIGIN".to_string(),
            "https://blobs.demo.kagidrop.app".to_string(),
        ),
        (
            "R2_ACCESS_KEY_ID".to_string(),
            EXAMPLE_R2_ACCESS_KEY_ID.to_string(),
        ),
        (
            "R2_SECRET_ACCESS_KEY".to_string(),
            EXAMPLE_R2_SECRET_ACCESS_KEY.to_string(),
        ),
    ]);
    assert!(matches!(
        AppConfig::from_map(&prod_placeholder_r2),
        Err(ConfigError::Invalid {
            key: "R2_ACCESS_KEY_ID",
            ..
        })
    ));
    prod_placeholder_r2.insert("R2_ACCESS_KEY_ID".to_string(), "real_ak_id".to_string());
    assert!(matches!(
        AppConfig::from_map(&prod_placeholder_r2),
        Err(ConfigError::Invalid {
            key: "R2_SECRET_ACCESS_KEY",
            ..
        })
    ));

    // Log scrubber redacts R2/AWS secret markers
    let scrubbed = redact_sensitive_text(
        r#"r2_access_key_id=ak_secret_1 aws_secret_access_key="sk_secret_2" {"r2_secret_access_key":"sk_json_3","aws_access_key_id":"ak_json_4"}"#,
    );
    for leaked in ["ak_secret_1", "sk_secret_2", "sk_json_3", "ak_json_4"] {
        assert!(!scrubbed.contains(leaked), "leaked '{leaked}' in {scrubbed}");
    }
}

#[test]
fn binary_aborts_when_r2_backend_missing_credentials() {
    let bin = env!("CARGO_BIN_EXE_kagidrop-api");
    let tmp = TempDirGuard::new("bin_r2_abort");
    let db_path = tmp.path().join("abort.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));

    let output = Command::new(bin)
        .env_clear()
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", TEST_SEED_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", expected_pubkey_hex())
        .env("STORAGE_BACKEND", "r2")
        .env("R2_BUCKET", "kagidrop-test")
        .env("R2_ENDPOINT", "https://example.r2.cloudflarestorage.com")
        .env("R2_PUBLIC_ORIGIN", "https://blobs.demo.kagidrop.app")
        .env("DATABASE_URL", &db_url)
        .env("BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("failed to execute kagidrop-api binary");

    assert!(
        !output.status.success(),
        "kagidrop-api must abort pre-bind when STORAGE_BACKEND=r2 lacks credentials"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("R2_ACCESS_KEY_ID"),
        "expected missing R2 credentials diagnostic on stderr, got: {stderr}"
    );
}

#[tokio::test]
async fn binary_local_mode_wires_sqlite_local_store_and_serves_cut1_preview() {
    let tmp = TempDirGuard::new("bin_local_serve");
    let blobs_dir = tmp.path().join("blobs");
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));

    let local_store = LocalBlobStore::new(&blobs_dir);
    local_store.ensure_root_dir().await.unwrap();
    let repo = SqliteDropRepository::connect(&db_url).await.unwrap();

    let drop_id = DropId::new();
    let preview_bytes = b"\x89PNG\r\n\x1a\npreview-payload".to_vec();
    local_store
        .put_preview(&drop_id, preview_bytes.clone(), "image/png")
        .await
        .unwrap();
    local_store
        .put_ciphertext(&drop_id, b"ciphertext-payload".to_vec())
        .await
        .unwrap();

    let now = now_unix();
    repo.insert_drop(&sample_drop_record(
        drop_id.clone(),
        DropStatus::Pending,
        0x91,
        "image/png",
        now - 1,
        now + 3600,
    ))
    .await
    .unwrap();
    repo.pool().close().await;
    drop(repo);

    // Reserve an ephemeral free loopback port
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");

    let bin = env!("CARGO_BIN_EXE_kagidrop-api");
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    for passthrough in ["SYSTEMROOT", "SystemRoot", "WINDIR", "TEMP", "TMP", "PATH"] {
        if let Some(val) = std::env::var_os(passthrough) {
            cmd.env(passthrough, val);
        }
    }
    let child = cmd
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", TEST_SEED_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", expected_pubkey_hex())
        .env("STORAGE_BACKEND", "local")
        .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
        .env("DATABASE_URL", &db_url)
        .env("BLOB_TTL_SECS", "60")
        .env("BIND_ADDR", &bind_addr)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn kagidrop-api binary");
    let mut guard = ChildKillGuard::new(child);

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    let config_url = format!("http://{bind_addr}/api/config");
    let mut ready = false;
    for _ in 0..40 {
        if let Some(child_mut) = guard.0.as_mut()
            && let Some(status) = child_mut.try_wait().unwrap()
        {
            let mut err_buf = String::new();
            if let Some(mut stderr) = child_mut.stderr.take() {
                use std::io::Read as _;
                let _ = stderr.read_to_string(&mut err_buf);
            }
            panic!("kagidrop-api exited prematurely with {status}: {err_buf}");
        }
        if let Ok(resp) = client.get(&config_url).send().await
            && resp.status() == StatusCode::OK
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "kagidrop-api did not start listening on {bind_addr}");

    let preview_url = format!("http://{bind_addr}/api/drops/{drop_id}/preview");
    let resp = client.get(&preview_url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        resp.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.as_ref(), preview_bytes.as_slice());
}
