use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use ed25519_dalek::SigningKey;
use tower::ServiceExt;

use kagidrop_api::adapters::http::build_router;
use kagidrop_api::adapters::http::error::ApiError;
use kagidrop_api::adapters::logging::redact_sensitive_text;
use kagidrop_api::application::config::{AppConfig, ConfigError};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{RebalancerMode, StorageBackend};

const TEST_SEED_HEX: &str = "0101010101010101010101010101010101010101010101010101010101010101";

fn expected_pubkey_hex() -> String {
    let key = SigningKey::from_bytes(&[0x01u8; 32]);
    hex::encode(key.verifying_key().to_bytes())
}

fn base_valid_env() -> HashMap<String, String> {
    HashMap::from([
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        ("WORKER_ED25519_PRIVKEY".to_string(), TEST_SEED_HEX.to_string()),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            expected_pubkey_hex(),
        ),
    ])
}

#[test]
fn config_loads_fibt_and_blk2_blk3_defaults_and_overrides() {
    let cfg = AppConfig::from_map(&base_valid_env()).expect("valid Fibt config should load");
    assert_eq!(cfg.network_currency, "Fibt");
    assert_eq!(cfg.storage_backend, StorageBackend::Local);
    assert_eq!(cfg.rebalancer_mode, RebalancerMode::Auto);
    assert_eq!(cfg.max_upload_bytes, 262_144_000);
    assert!(!cfg.can_reissue_enabled);
    assert_eq!(cfg.default_invoice_expiry_secs, 86_400);
    assert_eq!(cfg.settle_safety_margin_secs, 300);
    assert_eq!(cfg.blob_ttl_secs, 604_800);
    assert_eq!(cfg.rate_limit_drops_per_min, 10);
    assert_eq!(cfg.rate_limit_drops_burst, 5);
    assert_eq!(cfg.rate_limit_demo_pay_per_min, 30);
    assert_eq!(cfg.rate_limit_demo_pay_burst, 10);

    let mut overrides = base_valid_env();
    overrides.insert("STORAGE_BACKEND".to_string(), "r2".to_string());
    overrides.insert("REBALANCER_MODE".to_string(), "manual".to_string());
    overrides.insert("MAX_UPLOAD_BYTES".to_string(), "52428800".to_string());
    overrides.insert("ENABLE_HOLD_INVOICE_REISSUE".to_string(), "true".to_string());
    overrides.insert("DEFAULT_INVOICE_EXPIRY_SECS".to_string(), "15".to_string());
    overrides.insert("SETTLE_SAFETY_MARGIN_SECS".to_string(), "5".to_string());
    overrides.insert("BLOB_TTL_SECS".to_string(), "10".to_string());
    overrides.insert("RATE_LIMIT_DROPS_PER_MIN".to_string(), "120".to_string());
    overrides.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "120".to_string());

    let cfg2 = AppConfig::from_map(&overrides).expect("overrides should parse cleanly");
    assert_eq!(cfg2.storage_backend, StorageBackend::R2);
    assert_eq!(cfg2.rebalancer_mode, RebalancerMode::Manual);
    assert_eq!(cfg2.max_upload_bytes, 52_428_800);
    assert!(cfg2.can_reissue_enabled);
    assert_eq!(cfg2.default_invoice_expiry_secs, 15);
    assert_eq!(cfg2.settle_safety_margin_secs, 5);
    assert_eq!(cfg2.blob_ttl_secs, 10);
    assert_eq!(cfg2.rate_limit_drops_per_min, 120);
    assert_eq!(cfg2.rate_limit_demo_pay_per_min, 120);
}

#[test]
fn config_rejects_mainnet_fibb_and_pubkey_mismatch() {
    let mut mainnet = base_valid_env();
    mainnet.insert("FIBER_NETWORK_CURRENCY".to_string(), "Fibb".to_string());
    assert!(matches!(
        AppConfig::from_map(&mainnet),
        Err(ConfigError::MainnetForbidden(ref c)) if c == "Fibb"
    ));

    let mut mismatched = base_valid_env();
    mismatched.insert(
        "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
        "ff".repeat(32),
    );
    assert!(matches!(
        AppConfig::from_map(&mismatched),
        Err(ConfigError::WorkerKeyMismatch)
    ));
}

#[test]
fn binary_aborts_on_mainnet_currency_fibb() {
    let bin = env!("CARGO_BIN_EXE_kagidrop-api");
    let output = Command::new(bin)
        .env_clear()
        .env("FIBER_NETWORK_CURRENCY", "Fibb")
        .env("WORKER_ED25519_PRIVKEY", TEST_SEED_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", expected_pubkey_hex())
        .env("BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("failed to execute kagidrop-api binary");

    assert!(
        !output.status.success(),
        "kagidrop-api must abort when FIBER_NETWORK_CURRENCY=Fibb"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Fibb") || stderr.contains("FIBER_NETWORK_CURRENCY"),
        "expected diagnostic error on stderr, got: {stderr}"
    );
}

#[test]
fn binary_aborts_on_worker_pubkey_mismatch() {
    let bin = env!("CARGO_BIN_EXE_kagidrop-api");
    let output = Command::new(bin)
        .env_clear()
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", TEST_SEED_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", "00".repeat(32))
        .env("BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("failed to execute kagidrop-api binary");

    assert!(
        !output.status.success(),
        "kagidrop-api must abort when pubkey mismatches privkey"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("EXPECTED_WORKER_PUBKEY_ED25519"),
        "expected pubkey mismatch diagnostic on stderr, got: {stderr}"
    );
}

#[tokio::test]
async fn get_api_config_returns_exact_non_secret_contract() {
    let cfg = Arc::new(AppConfig::from_map(&base_valid_env()).unwrap());
    let app = build_router(cfg);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "max_upload_bytes": 262_144_000u64,
            "rebalancer_mode": "auto",
            "can_reissue_enabled": false,
            "network_currency": "Fibt"
        })
    );
}

#[tokio::test]
async fn canonical_error_envelope_formats_404_and_429_retry_after() {
    let cfg = Arc::new(AppConfig::from_map(&base_valid_env()).unwrap());
    let app = build_router(cfg);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/does-not-exist")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["code"], "NOT_FOUND");
    assert!(json["error"]["message"].as_str().is_some());
    assert!(json["error"].get("retry_after_secs").is_none());

    let busy_resp = ApiError::from(DomainError::WorkerBusy {
        retry_after_secs: 5,
    })
    .into_response();
    assert_eq!(busy_resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        busy_resp
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
    let busy_body = axum::body::to_bytes(busy_resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let busy_json: serde_json::Value = serde_json::from_slice(&busy_body).unwrap();
    assert_eq!(busy_json["error"]["code"], "WORKER_BUSY");
    assert_eq!(busy_json["error"]["retry_after_secs"], 5);
}

#[test]
fn debug_format_and_log_scrubber_never_expose_secrets() {
    let cfg = AppConfig::from_map(&base_valid_env()).unwrap();
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(TEST_SEED_HEX));
    assert!(dbg.contains("[REDACTED]"));

    let raw_log = "GET /d/kd_01J#s=AbCdEfGhIjKlMnOpQrStUv seller_token=secret123 preimage_hex=deadbeef";
    let scrubbed = redact_sensitive_text(raw_log);
    assert!(!scrubbed.contains("AbCdEfGhIjKlMnOpQrStUv"));
    assert!(!scrubbed.contains("secret123"));
    assert!(!scrubbed.contains("deadbeef"));
    assert!(scrubbed.contains("#s=[REDACTED]"));
    assert!(scrubbed.contains("seller_token=[REDACTED]"));
    assert!(scrubbed.contains("preimage_hex=[REDACTED]"));
}
