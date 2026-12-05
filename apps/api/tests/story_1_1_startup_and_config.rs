use std::collections::HashMap;
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use ed25519_dalek::SigningKey;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;

use kagidrop_api::adapters::http::build_router;
use kagidrop_api::adapters::http::error::ApiError;
use kagidrop_api::adapters::logging::{ScrubbingWriter, redact_sensitive_text};
use kagidrop_api::application::config::{
    AppConfig, ConfigError, DEFAULT_FINAL_EXPIRY_DELTA_MS, DEFAULT_MAX_FEE_RATE_PPM,
};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, HoldInvoiceParams, RebalancerMode, StorageBackend, UdtTypeScript,
};

const TEST_SEED_HEX: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const NON_EXAMPLE_SEED_HEX: &str =
    "0202020202020202020202020202020202020202020202020202020202020202";

fn pubkey_hex_for_seed(seed_byte: u8) -> String {
    let key = SigningKey::from_bytes(&[seed_byte; 32]);
    hex::encode(key.verifying_key().to_bytes())
}

fn expected_pubkey_hex() -> String {
    pubkey_hex_for_seed(0x01)
}

fn base_valid_env() -> HashMap<String, String> {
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
    ])
}

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct SharedScrubbingMakeWriter(SharedBuf);

impl<'a> MakeWriter<'a> for SharedScrubbingMakeWriter {
    type Writer = ScrubbingWriter<SharedBuf>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(self.0.clone())
    }
}

#[test]
fn config_loads_fibt_and_blk2_blk3_defaults_and_overrides() {
    let cfg = AppConfig::from_map(&base_valid_env()).expect("valid Fibt config should load");
    assert_eq!(cfg.kagidrop_env, "development");
    assert_eq!(cfg.bind_addr, "0.0.0.0:8080");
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
    assert_eq!(cfg.fnn_buyer_rpc_url, "http://fnn-buyer:8227");
    assert_eq!(cfg.fnn_lsp_rpc_url, "http://fnn-lsp:8227");
    assert_eq!(cfg.fnn_seller_rpc_url, "http://fnn-seller:8227");
    assert_eq!(cfg.ckb_devnet_rpc_url, "http://ckb-devnet:8114");
    assert_eq!(cfg.udt_type_script.hash_type, "type");
    assert_eq!(cfg.r2_bucket, None);

    let mut overrides = base_valid_env();
    overrides.insert("BIND_ADDR".to_string(), "127.0.0.1:9090".to_string());
    overrides.insert("STORAGE_BACKEND".to_string(), "r2".to_string());
    overrides.insert("R2_BUCKET".to_string(), "kagidrop-dev".to_string());
    overrides.insert(
        "R2_ENDPOINT".to_string(),
        "https://example.r2.cloudflarestorage.com".to_string(),
    );
    overrides.insert(
        "R2_PUBLIC_ORIGIN".to_string(),
        "https://blobs.demo.kagidrop.app/".to_string(),
    );
    overrides.insert(
        "FNN_BUYER_RPC_URL".to_string(),
        "http://127.0.0.1:18227/".to_string(),
    );
    overrides.insert(
        "FNN_LSP_RPC_URL".to_string(),
        "http://127.0.0.1:18228".to_string(),
    );
    overrides.insert(
        "FNN_SELLER_RPC_URL".to_string(),
        "http://127.0.0.1:18229".to_string(),
    );
    overrides.insert(
        "CKB_DEVNET_RPC_URL".to_string(),
        "http://127.0.0.1:18114".to_string(),
    );
    overrides.insert(
        "UDT_TYPE_SCRIPT_JSON".to_string(),
        format!(
            r#"{{"code_hash":"0x{}","hash_type":"data1","args":"0xabcd"}}"#,
            "55".repeat(32)
        ),
    );
    overrides.insert("REBALANCER_MODE".to_string(), "manual".to_string());
    overrides.insert("MAX_UPLOAD_BYTES".to_string(), "52428800".to_string());
    overrides.insert("ENABLE_HOLD_INVOICE_REISSUE".to_string(), "true".to_string());
    overrides.insert("DEFAULT_INVOICE_EXPIRY_SECS".to_string(), "15".to_string());
    overrides.insert("SETTLE_SAFETY_MARGIN_SECS".to_string(), "5".to_string());
    overrides.insert("BLOB_TTL_SECS".to_string(), "10".to_string());
    overrides.insert("RATE_LIMIT_DROPS_PER_MIN".to_string(), "120".to_string());
    overrides.insert("RATE_LIMIT_DROPS_BURST".to_string(), "25".to_string());
    overrides.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "120".to_string());
    overrides.insert("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "40".to_string());

    let cfg2 = AppConfig::from_map(&overrides).expect("overrides should parse cleanly");
    assert_eq!(cfg2.bind_addr, "127.0.0.1:9090");
    assert_eq!(cfg2.storage_backend, StorageBackend::R2);
    assert_eq!(cfg2.r2_bucket.as_deref(), Some("kagidrop-dev"));
    assert_eq!(
        cfg2.r2_endpoint.as_deref(),
        Some("https://example.r2.cloudflarestorage.com")
    );
    assert_eq!(
        cfg2.r2_public_origin.as_deref(),
        Some("https://blobs.demo.kagidrop.app")
    );
    assert_eq!(cfg2.fnn_buyer_rpc_url, "http://127.0.0.1:18227");
    assert_eq!(cfg2.fnn_lsp_rpc_url, "http://127.0.0.1:18228");
    assert_eq!(cfg2.fnn_seller_rpc_url, "http://127.0.0.1:18229");
    assert_eq!(cfg2.ckb_devnet_rpc_url, "http://127.0.0.1:18114");
    assert_eq!(cfg2.udt_type_script.hash_type, "data1");
    assert_eq!(cfg2.udt_type_script.args, "0xabcd");
    assert_eq!(cfg2.rebalancer_mode, RebalancerMode::Manual);
    assert_eq!(cfg2.max_upload_bytes, 52_428_800);
    assert!(cfg2.can_reissue_enabled);
    assert_eq!(cfg2.default_invoice_expiry_secs, 15);
    assert_eq!(cfg2.settle_safety_margin_secs, 5);
    assert_eq!(cfg2.blob_ttl_secs, 10);
    assert_eq!(cfg2.rate_limit_drops_per_min, 120);
    assert_eq!(cfg2.rate_limit_drops_burst, 25);
    assert_eq!(cfg2.rate_limit_demo_pay_per_min, 120);
    assert_eq!(cfg2.rate_limit_demo_pay_burst, 40);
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
fn config_rejects_missing_and_invalid_values() {
    for required in [
        "FIBER_NETWORK_CURRENCY",
        "WORKER_ED25519_PRIVKEY",
        "EXPECTED_WORKER_PUBKEY_ED25519",
    ] {
        let mut missing = base_valid_env();
        missing.remove(required);
        assert_eq!(
            AppConfig::from_map(&missing).unwrap_err(),
            ConfigError::Missing(required)
        );

        let mut blank = base_valid_env();
        blank.insert(required.to_string(), "   ".to_string());
        assert_eq!(
            AppConfig::from_map(&blank).unwrap_err(),
            ConfigError::Missing(required)
        );
    }

    let invalid_cases: Vec<(&str, String)> = vec![
        ("WORKER_ED25519_PRIVKEY", format!("0x{TEST_SEED_HEX}")),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519",
            expected_pubkey_hex().to_ascii_uppercase(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519",
            format!("0x{}", expected_pubkey_hex()),
        ),
        ("WORKER_ED25519_PRIVKEY", "abcd".to_string()),
        ("WORKER_ED25519_PRIVKEY", "z".repeat(64)),
        ("STORAGE_BACKEND", "s3".to_string()),
        ("REBALANCER_MODE", "semi".to_string()),
        ("BIND_ADDR", "not-a-socket-addr".to_string()),
        ("MAX_UPLOAD_BYTES", "50mb".to_string()),
        ("MAX_UPLOAD_BYTES", "0".to_string()),
        ("MAX_UPLOAD_BYTES", "9007199254740992".to_string()),
        ("ENABLE_HOLD_INVOICE_REISSUE", "yes".to_string()),
        ("DEFAULT_INVOICE_EXPIRY_SECS", "0".to_string()),
        ("SETTLE_SAFETY_MARGIN_SECS", "0".to_string()),
        ("SETTLE_SAFETY_MARGIN_SECS", "86400".to_string()),
        ("BLOB_TTL_SECS", "0".to_string()),
        ("RATE_LIMIT_DROPS_PER_MIN", "0".to_string()),
        ("RATE_LIMIT_DROPS_BURST", "0".to_string()),
        ("RATE_LIMIT_DEMO_PAY_PER_MIN", "0".to_string()),
        ("RATE_LIMIT_DEMO_PAY_BURST", "0".to_string()),
        ("FNN_BUYER_RPC_URL", "ftp://fnn-buyer:8227".to_string()),
        (
            "FNN_LSP_RPC_URL",
            "http://user:pass@fnn-lsp:8227".to_string(),
        ),
        ("FNN_SELLER_RPC_URL", "not-a-url".to_string()),
        ("CKB_DEVNET_RPC_URL", "https://*.ckb.local".to_string()),
        ("UDT_TYPE_SCRIPT_JSON", "{not-json".to_string()),
        (
            "UDT_TYPE_SCRIPT_JSON",
            r#"{"code_hash":"0x1234","hash_type":"type","args":"0x"}"#.to_string(),
        ),
        (
            "UDT_TYPE_SCRIPT_JSON",
            format!(
                r#"{{"code_hash":"0x{}","hash_type":"","args":"0x"}}"#,
                "11".repeat(32)
            ),
        ),
        (
            "UDT_TYPE_SCRIPT_JSON",
            format!(
                r#"{{"code_hash":"0x{}","hash_type":"type","args":"abcd"}}"#,
                "11".repeat(32)
            ),
        ),
        ("R2_PUBLIC_ORIGIN", "javascript:alert(1)".to_string()),
        (
            "R2_ENDPOINT",
            "https://key:secret@example.r2.cloudflarestorage.com".to_string(),
        ),
    ];

    for (key, value) in invalid_cases {
        let mut vars = base_valid_env();
        vars.insert(key.to_string(), value.clone());
        let err = AppConfig::from_map(&vars)
            .expect_err(&format!("expected {key}={value} to be rejected"));
        assert!(
            matches!(err, ConfigError::Invalid { key: k, .. } if k == key),
            "expected ConfigError::Invalid for {key}={value}, got {err:?}"
        );
    }
}

#[test]
fn config_validates_r2_requirements_and_production_hardening() {
    for missing_key in ["R2_BUCKET", "R2_ENDPOINT", "R2_PUBLIC_ORIGIN"] {
        let mut vars = base_valid_env();
        vars.insert("STORAGE_BACKEND".to_string(), "r2".to_string());
        vars.insert("R2_BUCKET".to_string(), "kagidrop-prod".to_string());
        vars.insert(
            "R2_ENDPOINT".to_string(),
            "https://example.r2.cloudflarestorage.com".to_string(),
        );
        vars.insert(
            "R2_PUBLIC_ORIGIN".to_string(),
            "https://blobs.demo.kagidrop.app".to_string(),
        );
        vars.remove(missing_key);
        assert_eq!(
            AppConfig::from_map(&vars).unwrap_err(),
            ConfigError::Missing(missing_key)
        );
    }

    // Production mode rejects the public example worker keypair
    let mut prod_example_key = base_valid_env();
    prod_example_key.insert("KAGIDROP_ENV".to_string(), "production".to_string());
    assert!(matches!(
        AppConfig::from_map(&prod_example_key),
        Err(ConfigError::Invalid {
            key: "WORKER_ED25519_PRIVKEY",
            ..
        })
    ));

    // Production mode rejects cleartext http:// R2 URLs
    let mut prod_http_r2 = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "production".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            NON_EXAMPLE_SEED_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            pubkey_hex_for_seed(0x02),
        ),
        ("STORAGE_BACKEND".to_string(), "r2".to_string()),
        ("R2_BUCKET".to_string(), "kagidrop-prod".to_string()),
        (
            "R2_ENDPOINT".to_string(),
            "https://example.r2.cloudflarestorage.com".to_string(),
        ),
        (
            "R2_PUBLIC_ORIGIN".to_string(),
            "http://blobs.demo.kagidrop.app".to_string(),
        ),
    ]);
    assert!(matches!(
        AppConfig::from_map(&prod_http_r2),
        Err(ConfigError::Invalid {
            key: "R2_PUBLIC_ORIGIN",
            ..
        })
    ));

    prod_http_r2.insert(
        "R2_PUBLIC_ORIGIN".to_string(),
        "https://blobs.demo.kagidrop.app".to_string(),
    );
    let prod_cfg = AppConfig::from_map(&prod_http_r2).expect("valid production config should load");
    assert_eq!(prod_cfg.kagidrop_env, "production");
}

#[test]
fn hold_invoice_params_align_with_fiber_v0_10_1_wire_contract() {
    let params = HoldInvoiceParams {
        amount_udt_base: 10_000_000,
        payment_hash_hex: format!("0x{}", "aa".repeat(32)),
        description: "KagiDrop #kd_01".to_string(),
        expiry_secs: 86_400,
        final_expiry_delta_ms: DEFAULT_FINAL_EXPIRY_DELTA_MS,
        udt_type_script: UdtTypeScript {
            code_hash: format!("0x{}", "00".repeat(32)),
            hash_type: "type".to_string(),
            args: "0x".to_string(),
        },
    };
    assert_eq!(params.final_expiry_delta_ms, 57_600_000);
    assert_eq!(DEFAULT_MAX_FEE_RATE_PPM, 16);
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

    let mut cut_overrides = base_valid_env();
    cut_overrides.insert("MAX_UPLOAD_BYTES".to_string(), "52428800".to_string());
    cut_overrides.insert("REBALANCER_MODE".to_string(), "manual".to_string());
    cut_overrides.insert("ENABLE_HOLD_INVOICE_REISSUE".to_string(), "true".to_string());
    let app_cut = build_router(Arc::new(AppConfig::from_map(&cut_overrides).unwrap()));
    let resp_cut = app_cut
        .oneshot(
            Request::builder()
                .uri("/api/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_cut.status(), StatusCode::OK);
    let cut_body = axum::body::to_bytes(resp_cut.into_body(), 1024 * 64)
        .await
        .unwrap();
    let cut_json: serde_json::Value = serde_json::from_slice(&cut_body).unwrap();
    assert_eq!(
        cut_json,
        serde_json::json!({
            "max_upload_bytes": 52_428_800u64,
            "rebalancer_mode": "manual",
            "can_reissue_enabled": true,
            "network_currency": "Fibt"
        })
    );
}

#[tokio::test]
async fn canonical_error_envelope_formats_404_405_and_all_domain_errors() {
    let cfg = Arc::new(AppConfig::from_map(&base_valid_env()).unwrap());
    let app = build_router(cfg);

    let resp_404 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/does-not-exist")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_404.status(), StatusCode::NOT_FOUND);
    let body_404 = axum::body::to_bytes(resp_404.into_body(), 1024 * 64)
        .await
        .unwrap();
    let json_404: serde_json::Value = serde_json::from_slice(&body_404).unwrap();
    assert_eq!(json_404["error"]["code"], "NOT_FOUND");
    assert!(json_404["error"]["message"].as_str().is_some());
    assert!(json_404["error"].get("retry_after_secs").is_none());

    let resp_405 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_405.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body_405 = axum::body::to_bytes(resp_405.into_body(), 1024 * 64)
        .await
        .unwrap();
    let json_405: serde_json::Value = serde_json::from_slice(&body_405).unwrap();
    assert_eq!(json_405["error"]["code"], "METHOD_NOT_ALLOWED");
    assert!(json_405["error"]["message"].as_str().is_some());

    struct ErrorCase {
        err: DomainError,
        expected_status: StatusCode,
        expected_code: &'static str,
        expected_retry: Option<u64>,
        must_not_leak: Option<&'static str>,
    }

    let cases = vec![
        ErrorCase {
            err: DomainError::InvalidInput("bad multipart".into()),
            expected_status: StatusCode::BAD_REQUEST,
            expected_code: "INVALID_INPUT",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::InvalidPrice("below 1 UDT".into()),
            expected_status: StatusCode::BAD_REQUEST,
            expected_code: "INVALID_UDT_PRICE",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::PayloadTooLarge("exceeds 250 MB".into()),
            expected_status: StatusCode::PAYLOAD_TOO_LARGE,
            expected_code: "PAYLOAD_TOO_LARGE",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::AntiBombRejected("ratio > 100:1".into()),
            expected_status: StatusCode::UNPROCESSABLE_ENTITY,
            expected_code: "ANTI_BOMB_REJECTED",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::Unauthorized("missing token".into()),
            expected_status: StatusCode::UNAUTHORIZED,
            expected_code: "UNAUTHORIZED",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::Forbidden("non-demo drop".into()),
            expected_status: StatusCode::FORBIDDEN,
            expected_code: "FORBIDDEN",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::NotFound("drop missing".into()),
            expected_status: StatusCode::NOT_FOUND,
            expected_code: "NOT_FOUND",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::Conflict("already held".into()),
            expected_status: StatusCode::CONFLICT,
            expected_code: "STATE_CONFLICT",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::RateLimited {
                retry_after_secs: 12,
            },
            expected_status: StatusCode::TOO_MANY_REQUESTS,
            expected_code: "RATE_LIMITED",
            expected_retry: Some(12),
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::WorkerBusy {
                retry_after_secs: 5,
            },
            expected_status: StatusCode::TOO_MANY_REQUESTS,
            expected_code: "WORKER_BUSY",
            expected_retry: Some(5),
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::NotImplemented("reissue disabled".into()),
            expected_status: StatusCode::NOT_IMPLEMENTED,
            expected_code: "NOT_IMPLEMENTED",
            expected_retry: None,
            must_not_leak: None,
        },
        ErrorCase {
            err: DomainError::UpstreamRpc("secret-internal-rpc-url".into()),
            expected_status: StatusCode::BAD_GATEWAY,
            expected_code: "FIBER_RPC_ERROR",
            expected_retry: None,
            must_not_leak: Some("secret-internal-rpc-url"),
        },
        ErrorCase {
            err: DomainError::Storage("secret-bucket-path".into()),
            expected_status: StatusCode::BAD_GATEWAY,
            expected_code: "STORAGE_ERROR",
            expected_retry: None,
            must_not_leak: Some("secret-bucket-path"),
        },
        ErrorCase {
            err: DomainError::ServiceUnavailable {
                message: "secret-node-down".into(),
                retry_after_secs: Some(7),
            },
            expected_status: StatusCode::SERVICE_UNAVAILABLE,
            expected_code: "SERVICE_UNAVAILABLE",
            expected_retry: Some(7),
            must_not_leak: Some("secret-node-down"),
        },
        ErrorCase {
            err: DomainError::Internal("secret-sqlite-trace".into()),
            expected_status: StatusCode::INTERNAL_SERVER_ERROR,
            expected_code: "INTERNAL_ERROR",
            expected_retry: None,
            must_not_leak: Some("secret-sqlite-trace"),
        },
    ];

    for case in cases {
        let ErrorCase {
            err,
            expected_status,
            expected_code,
            expected_retry,
            must_not_leak,
        } = case;
        let resp = ApiError::from(err).into_response();
        assert_eq!(resp.status(), expected_status);
        let retry_header = resp
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        assert_eq!(
            retry_header,
            expected_retry.map(|secs| secs.to_string()),
            "Retry-After header mismatch for {expected_code}"
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], expected_code);
        let msg = json["error"]["message"].as_str().unwrap();
        assert!(!msg.is_empty());
        assert_eq!(
            json["error"]
                .get("retry_after_secs")
                .and_then(|v| v.as_u64()),
            expected_retry
        );
        if let Some(secret_detail) = must_not_leak {
            assert!(
                !msg.contains(secret_detail),
                "HTTP error message leaked internal detail '{secret_detail}' for {expected_code}"
            );
        }
    }
}

#[test]
fn drop_id_generates_parses_canonicalizes_and_rejects_traversal() {
    let generated = DropId::new();
    assert!(generated.as_str().starts_with("kd_"));
    let round_trip = DropId::parse(generated.as_str()).expect("generated DropId must parse");
    assert_eq!(generated, round_trip);

    let lower = DropId::parse(&generated.as_str().to_ascii_lowercase())
        .expect("lowercase ULID should parse and canonicalize");
    assert_eq!(lower, generated);
    assert_eq!(lower.as_str(), generated.as_str());

    for invalid in [
        "",
        "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "drop_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "kd_",
        "kd_../etc/passwd",
        "kd_01ARZ3NDEKTSV4RRFFQ69G5FAo",
        "kd_01ARZ3NDEKTSV4RRFFQ69G5FA!",
    ] {
        assert!(
            DropId::parse(invalid).is_err(),
            "DropId::parse should reject '{invalid}'"
        );
        let json_str = serde_json::to_string(invalid).unwrap();
        assert!(
            serde_json::from_str::<DropId>(&json_str).is_err(),
            "Deserialize<DropId> should reject '{invalid}'"
        );
    }

    let valid_json = serde_json::to_string(&generated).unwrap();
    let deserialized: DropId = serde_json::from_str(&valid_json).unwrap();
    assert_eq!(deserialized, generated);
}

#[test]
fn debug_format_and_log_scrubber_never_expose_secrets() {
    let cfg = AppConfig::from_map(&base_valid_env()).unwrap();
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(TEST_SEED_HEX));
    assert!(dbg.contains("[REDACTED]"));

    let raw_log = concat!(
        r#"GET /d/kd_01J#s=AbCdEfGhIjKlMnOpQrStUv&salt=xyz&%23s=encsalt&%23s%3Durlenc "#,
        r#"seller_token=secret123 seller_token="quotedtok" preimage_hex=deadbeef "#,
        r#"worker_ed25519_privkey=privhex123 X-Seller-Token: "hdrquoted" "#,
        r#"salt: colonsecret Authorization: Bearer jwt_tok_123, ok=1"#,
    );
    let scrubbed = redact_sensitive_text(raw_log);
    for secret in [
        "AbCdEfGhIjKlMnOpQrStUv",
        "xyz",
        "encsalt",
        "urlenc",
        "secret123",
        "quotedtok",
        "deadbeef",
        "privhex123",
        "hdrquoted",
        "colonsecret",
        "jwt_tok_123",
    ] {
        assert!(
            !scrubbed.contains(secret),
            "scrubbed log still contained '{secret}': {scrubbed}"
        );
    }
    assert!(scrubbed.contains("#s=[REDACTED]&salt=[REDACTED]&%23s=[REDACTED]&%23s%3D[REDACTED]"));
    assert!(scrubbed.contains(r#"seller_token="[REDACTED]""#));
    assert!(scrubbed.contains("worker_ed25519_privkey=[REDACTED]"));
    assert!(scrubbed.contains(r#"X-Seller-Token: "[REDACTED]""#));
    assert!(scrubbed.contains("salt: [REDACTED]"));
    assert!(scrubbed.contains("Authorization: [REDACTED], ok=1"));

    // Escaped quotes inside JSON strings must remain valid JSON and redact escaped JSON fields (both quoted and unquoted scalars)
    let json_log = r#"{"msg":"seller_token=foo\"bar","seller_token":"tok_abc","preimage_hex":"cafebabe","X-Seller-Token":"hdr_secret","nested":"{\"seller_token\":\"escapedtok\",\"payment_preimage\":\"escapedk\",\"preimage_k\":123456}","level":"info"}"#;
    let scrubbed_json_str = redact_sensitive_text(json_log);
    let parsed: serde_json::Value =
        serde_json::from_str(&scrubbed_json_str).expect("scrubbed JSON log must remain valid JSON");
    assert_eq!(parsed["seller_token"], "[REDACTED]");
    assert_eq!(parsed["preimage_hex"], "[REDACTED]");
    assert_eq!(parsed["X-Seller-Token"], "[REDACTED]");
    assert!(!scrubbed_json_str.contains("foo"));
    assert!(!scrubbed_json_str.contains("escapedtok"));
    assert!(!scrubbed_json_str.contains("escapedk"));
    assert!(!scrubbed_json_str.contains("123456"));

    // Scrub preimage_k, k_aes, %3d-encoded query markers, and S3 presigned x-amz-* params
    let s3_and_key_log = concat!(
        "GET https://bucket.r2.cloudflarestorage.com/obj?X-Amz-Signature=sigsecret99&X-Amz-Security-Token=toksec88&X-Amz-Credential=cred77 ",
        "salt_b64url%3Dsaltenc66&seller_token%3Dtokenc55&preimage_hex%3Dprehex44 ",
        "preimage_k=rawk33 k_aes: aeshex22"
    );
    let scrubbed_s3 = redact_sensitive_text(s3_and_key_log);
    for secret in [
        "sigsecret99",
        "toksec88",
        "cred77",
        "saltenc66",
        "tokenc55",
        "prehex44",
        "rawk33",
        "aeshex22",
    ] {
        assert!(
            !scrubbed_s3.contains(secret),
            "scrubbed log leaked '{secret}': {scrubbed_s3}"
        );
    }

    // Verify ScrubbingWriter flushes >16 KiB non-newline writes without unbounded growth
    let sink = SharedBuf::default();
    {
        let mut writer = ScrubbingWriter::new(sink.clone());
        let padding = "x".repeat(16_400);
        let payload = format!("{padding} seller_token=unflushedsecret");
        writer.write_all(payload.as_bytes()).unwrap();
        let flushed_mid = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            !flushed_mid.is_empty(),
            "ScrubbingWriter should flush once buffer reaches 16 KiB even without newline"
        );
        assert!(!flushed_mid.contains("unflushedsecret"));
    }
}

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

#[tokio::test]
async fn tracing_json_layer_scrubs_router_spans_and_api_errors_end_to_end() {
    static GLOBAL_TRACING_INIT: std::sync::Once = std::sync::Once::new();
    GLOBAL_TRACING_INIT.call_once(|| {
        let _ = tracing::subscriber::set_global_default(AlwaysEnabledNoopSubscriber);
    });

    let sink = SharedBuf::default();
    let make_writer = SharedScrubbingMakeWriter(sink.clone());
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_current_span(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(FmtSpan::CLOSE)
        .with_writer(make_writer)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let cfg = Arc::new(AppConfig::from_map(&base_valid_env()).unwrap());
    let app = build_router(cfg);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/does-not-exist?salt=urisecret&seller_token=tok123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let router_logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        !router_logged.trim().is_empty(),
        "TraceLayer must emit JSON span/request logs at DEBUG"
    );
    assert!(
        router_logged.contains("/api/does-not-exist"),
        "expected scrubbed request URI in router log: {router_logged}"
    );
    assert!(
        router_logged.contains("[REDACTED]"),
        "expected URI query secrets redacted in router log: {router_logged}"
    );

    let err_resp = ApiError::from(DomainError::UpstreamRpc(
        r#"rpc body: {"seller_token":"secret_json_tok","payment_preimage":"deadbeef_k"}"#.into(),
    ))
    .into_response();
    assert_eq!(err_resp.status(), StatusCode::BAD_GATEWAY);

    drop(_guard);
    let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(!logged.is_empty());
    for leaked in ["urisecret", "tok123", "secret_json_tok", "deadbeef_k"] {
        assert!(
            !logged.contains(leaked),
            "JSON tracing log leaked '{leaked}': {logged}"
        );
    }
    assert!(logged.contains("[REDACTED]"));
    for line in logged.lines().filter(|l| !l.trim().is_empty()) {
        let parsed: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid JSON log line ({e}): {line}"));
        assert!(parsed.is_object());
    }
}
