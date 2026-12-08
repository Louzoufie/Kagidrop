//! Startup configuration loader enforcing Mode B devnet and Ed25519 key invariants (`AD-1`, `AD-2`, `AD-5`).

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;

use ed25519_dalek::SigningKey;
use reqwest::Url;
use serde::Serialize;
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::domain::models::{RebalancerMode, StorageBackend, UdtTypeScript};

pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 262_144_000;
pub const DEFAULT_INVOICE_EXPIRY_SECS: u64 = 86_400;
pub const DEFAULT_SETTLE_SAFETY_MARGIN_SECS: u64 = 300;
pub const DEFAULT_BLOB_TTL_SECS: u64 = 604_800;
pub const DEFAULT_RATE_LIMIT_DROPS_PER_MIN: u32 = 10;
pub const DEFAULT_RATE_LIMIT_DROPS_BURST: u32 = 5;
pub const DEFAULT_RATE_LIMIT_DEMO_PAY_PER_MIN: u32 = 30;
pub const DEFAULT_RATE_LIMIT_DEMO_PAY_BURST: u32 = 10;
pub const DEFAULT_BIND_ADDR: &str = "0.0.0.0:8080";
pub const DEFAULT_DATABASE_URL: &str = "sqlite://./data/kagidrop.db";
pub const DEFAULT_LOCAL_STORAGE_DIR: &str = "./data/blobs";
pub const DEFAULT_KAGIDROP_ENV: &str = "development";
pub const DEFAULT_FNN_BUYER_RPC_URL: &str = "http://fnn-buyer:8227";
pub const DEFAULT_FNN_LSP_RPC_URL: &str = "http://fnn-lsp:8227";
pub const DEFAULT_FNN_SELLER_RPC_URL: &str = "http://fnn-seller:8227";
pub const DEFAULT_CKB_DEVNET_RPC_URL: &str = "http://ckb-devnet:8114";
pub const DEFAULT_FINAL_EXPIRY_DELTA_MS: u64 = 57_600_000;
pub const DEFAULT_MAX_FEE_RATE_PPM: u64 = 16;
pub const MAX_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub const MAX_SAFE_DURATION_SECS: u64 = (i64::MAX as u64) / 2;
pub const EXAMPLE_WORKER_PRIVKEY_HEX: &str =
    "0101010101010101010101010101010101010101010101010101010101010101";
pub const EXAMPLE_R2_ACCESS_KEY_ID: &str = "replace-with-r2-access-key-id";
pub const EXAMPLE_R2_SECRET_ACCESS_KEY: &str = "replace-with-r2-secret-access-key";

const KNOWN_ENV_KEYS: &[&str] = &[
    "KAGIDROP_ENV",
    "FIBER_NETWORK_CURRENCY",
    "WORKER_ED25519_PRIVKEY",
    "EXPECTED_WORKER_PUBKEY_ED25519",
    "STORAGE_BACKEND",
    "REBALANCER_MODE",
    "BIND_ADDR",
    "MAX_UPLOAD_BYTES",
    "DEFAULT_INVOICE_EXPIRY_SECS",
    "SETTLE_SAFETY_MARGIN_SECS",
    "BLOB_TTL_SECS",
    "RATE_LIMIT_DROPS_PER_MIN",
    "RATE_LIMIT_DROPS_BURST",
    "RATE_LIMIT_DEMO_PAY_PER_MIN",
    "RATE_LIMIT_DEMO_PAY_BURST",
    "FNN_BUYER_RPC_URL",
    "FNN_LSP_RPC_URL",
    "FNN_SELLER_RPC_URL",
    "CKB_DEVNET_RPC_URL",
    "UDT_TYPE_SCRIPT_JSON",
    "DATABASE_URL",
    "LOCAL_STORAGE_DIR",
    "R2_BUCKET",
    "R2_ENDPOINT",
    "R2_PUBLIC_ORIGIN",
    "R2_ACCESS_KEY_ID",
    "AWS_ACCESS_KEY_ID",
    "R2_SECRET_ACCESS_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "DEMO_BOOTSTRAPPER_ENABLED",
    "ENABLE_HOLD_INVOICE_REISSUE",
];

/// Public non-secret runtime flags exposed via `GET /api/config` (`AD-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicConfigDto {
    pub max_upload_bytes: u64,
    pub rebalancer_mode: RebalancerMode,
    pub can_reissue_enabled: bool,
    pub network_currency: String,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required configuration variable: {0}")]
    Missing(&'static str),

    #[error("invalid value for {key}: {reason}")]
    Invalid { key: &'static str, reason: String },

    #[error(
        "refusing startup: FIBER_NETWORK_CURRENCY must be 'Fibt' (devnet), got '{0}' — Mode B is strictly forbidden on mainnet ('Fibb')"
    )]
    MainnetForbidden(String),

    #[error(
        "refusing startup: derived pubkey from WORKER_ED25519_PRIVKEY does not match EXPECTED_WORKER_PUBKEY_ED25519"
    )]
    WorkerKeyMismatch,
}

pub struct AppConfig {
    pub kagidrop_env: String,
    pub bind_addr: String,
    pub network_currency: String,
    pub storage_backend: StorageBackend,
    pub rebalancer_mode: RebalancerMode,
    pub max_upload_bytes: u64,
    pub can_reissue_enabled: bool,
    pub demo_bootstrapper_enabled: bool,
    pub default_invoice_expiry_secs: u64,
    pub settle_safety_margin_secs: u64,
    pub blob_ttl_secs: u64,
    pub rate_limit_drops_per_min: u32,
    pub rate_limit_drops_burst: u32,
    pub rate_limit_demo_pay_per_min: u32,
    pub rate_limit_demo_pay_burst: u32,
    pub fnn_buyer_rpc_url: String,
    pub fnn_lsp_rpc_url: String,
    pub fnn_seller_rpc_url: String,
    pub ckb_devnet_rpc_url: String,
    pub udt_type_script: UdtTypeScript,
    pub database_url: String,
    pub local_storage_dir: String,
    pub r2_bucket: Option<String>,
    pub r2_endpoint: Option<String>,
    pub r2_public_origin: Option<String>,
    pub r2_access_key_id: Option<Zeroizing<String>>,
    pub r2_secret_access_key: Option<Zeroizing<String>>,
    pub worker_ed25519_privkey: Zeroizing<[u8; 32]>,
    pub expected_worker_pubkey_ed25519: String,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("kagidrop_env", &self.kagidrop_env)
            .field("bind_addr", &self.bind_addr)
            .field("network_currency", &self.network_currency)
            .field("storage_backend", &self.storage_backend)
            .field("rebalancer_mode", &self.rebalancer_mode)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("can_reissue_enabled", &self.can_reissue_enabled)
            .field("demo_bootstrapper_enabled", &self.demo_bootstrapper_enabled)
            .field(
                "default_invoice_expiry_secs",
                &self.default_invoice_expiry_secs,
            )
            .field("settle_safety_margin_secs", &self.settle_safety_margin_secs)
            .field("blob_ttl_secs", &self.blob_ttl_secs)
            .field("rate_limit_drops_per_min", &self.rate_limit_drops_per_min)
            .field("rate_limit_drops_burst", &self.rate_limit_drops_burst)
            .field(
                "rate_limit_demo_pay_per_min",
                &self.rate_limit_demo_pay_per_min,
            )
            .field("rate_limit_demo_pay_burst", &self.rate_limit_demo_pay_burst)
            .field("fnn_buyer_rpc_url", &self.fnn_buyer_rpc_url)
            .field("fnn_lsp_rpc_url", &self.fnn_lsp_rpc_url)
            .field("fnn_seller_rpc_url", &self.fnn_seller_rpc_url)
            .field("ckb_devnet_rpc_url", &self.ckb_devnet_rpc_url)
            .field("udt_type_script", &self.udt_type_script)
            .field("database_url", &self.database_url)
            .field("local_storage_dir", &self.local_storage_dir)
            .field("r2_bucket", &self.r2_bucket)
            .field("r2_endpoint", &self.r2_endpoint)
            .field("r2_public_origin", &self.r2_public_origin)
            .field(
                "r2_access_key_id",
                &self.r2_access_key_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "r2_secret_access_key",
                &self.r2_secret_access_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("worker_ed25519_privkey", &"[REDACTED]")
            .field(
                "expected_worker_pubkey_ed25519",
                &self.expected_worker_pubkey_ed25519,
            )
            .finish()
    }
}

impl AppConfig {
    /// Loads configuration from process environment variables before HTTP bind.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_os_vars(std::env::vars_os())
    }

    /// Loads configuration from an explicit OS-string iterator, failing closed on non-UTF-8 known KagiDrop keys.
    pub fn from_os_vars<I>(vars: I) -> Result<Self, ConfigError>
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        let mut env_map: HashMap<String, String> = HashMap::new();
        for (raw_k, raw_v) in vars {
            let Some(key_str) = raw_k.to_str() else {
                continue;
            };
            let Some(&known_key) = KNOWN_ENV_KEYS.iter().find(|&&candidate| candidate == key_str)
            else {
                continue;
            };
            let Ok(val_str) = raw_v.into_string() else {
                for val in env_map.values_mut() {
                    val.zeroize();
                }
                return Err(ConfigError::Invalid {
                    key: known_key,
                    reason: "environment variable value is not valid UTF-8".to_string(),
                });
            };
            env_map.insert(known_key.to_string(), val_str);
        }
        let res = Self::from_map(&env_map);
        for val in env_map.values_mut() {
            val.zeroize();
        }
        res
    }

    /// Parses and validates configuration from an explicit map (testable without global env mutation).
    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self, ConfigError> {
        let kagidrop_env = vars
            .get("KAGIDROP_ENV")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_KAGIDROP_ENV.to_string());
        if !matches!(kagidrop_env.as_str(), "development" | "test" | "production") {
            return Err(ConfigError::Invalid {
                key: "KAGIDROP_ENV",
                reason: format!(
                    "expected 'development', 'test', or 'production', got '{kagidrop_env}'"
                ),
            });
        }
        let is_production = kagidrop_env == "production";

        let currency = vars
            .get("FIBER_NETWORK_CURRENCY")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or(ConfigError::Missing("FIBER_NETWORK_CURRENCY"))?;

        if currency != "Fibt" {
            return Err(ConfigError::MainnetForbidden(currency.to_string()));
        }

        let privkey_hex = vars
            .get("WORKER_ED25519_PRIVKEY")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or(ConfigError::Missing("WORKER_ED25519_PRIVKEY"))?;

        let expected_pubkey_raw = vars
            .get("EXPECTED_WORKER_PUBKEY_ED25519")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or(ConfigError::Missing("EXPECTED_WORKER_PUBKEY_ED25519"))?;

        let worker_ed25519_privkey = decode_hex_32(privkey_hex, "WORKER_ED25519_PRIVKEY")?;
        if is_production && privkey_hex == EXAMPLE_WORKER_PRIVKEY_HEX {
            return Err(ConfigError::Invalid {
                key: "WORKER_ED25519_PRIVKEY",
                reason: "example placeholder private key is forbidden when KAGIDROP_ENV=production"
                    .to_string(),
            });
        }
        let expected_pubkey_bytes =
            decode_hex_32(expected_pubkey_raw, "EXPECTED_WORKER_PUBKEY_ED25519")?;
        let expected_worker_pubkey_ed25519 = hex::encode(*expected_pubkey_bytes);

        let signing_key = SigningKey::from_bytes(&worker_ed25519_privkey);
        let derived_pubkey_hex = hex::encode(signing_key.verifying_key().to_bytes());
        let matches: bool = derived_pubkey_hex
            .as_bytes()
            .ct_eq(expected_worker_pubkey_ed25519.as_bytes())
            .into();

        if !matches {
            return Err(ConfigError::WorkerKeyMismatch);
        }

        let storage_backend = match vars
            .get("STORAGE_BACKEND")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") | Some("local") => StorageBackend::Local,
            Some("r2") => StorageBackend::R2,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    key: "STORAGE_BACKEND",
                    reason: format!("expected 'r2' or 'local', got '{other}'"),
                });
            }
        };

        let rebalancer_mode = match vars
            .get("REBALANCER_MODE")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") | Some("auto") => RebalancerMode::Auto,
            Some("manual") => RebalancerMode::Manual,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    key: "REBALANCER_MODE",
                    reason: format!("expected 'auto' or 'manual', got '{other}'"),
                });
            }
        };

        let bind_addr = vars
            .get("BIND_ADDR")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_BIND_ADDR)
            .to_string();
        bind_addr
            .parse::<SocketAddr>()
            .map_err(|err| ConfigError::Invalid {
                key: "BIND_ADDR",
                reason: format!("expected socket address (ip:port): {err}"),
            })?;

        let max_upload_bytes = parse_u64_bounded(
            vars,
            "MAX_UPLOAD_BYTES",
            DEFAULT_MAX_UPLOAD_BYTES,
            1,
            MAX_JS_SAFE_INTEGER,
        )?;
        let default_invoice_expiry_secs = parse_u64_bounded(
            vars,
            "DEFAULT_INVOICE_EXPIRY_SECS",
            DEFAULT_INVOICE_EXPIRY_SECS,
            1,
            MAX_JS_SAFE_INTEGER / 2,
        )?;
        let settle_safety_margin_secs = parse_u64_bounded(
            vars,
            "SETTLE_SAFETY_MARGIN_SECS",
            DEFAULT_SETTLE_SAFETY_MARGIN_SECS,
            1,
            MAX_SAFE_DURATION_SECS,
        )?;
        if settle_safety_margin_secs >= default_invoice_expiry_secs {
            return Err(ConfigError::Invalid {
                key: "SETTLE_SAFETY_MARGIN_SECS",
                reason: format!(
                    "must be strictly less than DEFAULT_INVOICE_EXPIRY_SECS ({default_invoice_expiry_secs})"
                ),
            });
        }
        let blob_ttl_secs = parse_u64_bounded(
            vars,
            "BLOB_TTL_SECS",
            DEFAULT_BLOB_TTL_SECS,
            1,
            MAX_SAFE_DURATION_SECS,
        )?;
        let rate_limit_drops_per_min = parse_u32_nonzero(
            vars,
            "RATE_LIMIT_DROPS_PER_MIN",
            DEFAULT_RATE_LIMIT_DROPS_PER_MIN,
        )?;
        let rate_limit_drops_burst = parse_u32_nonzero(
            vars,
            "RATE_LIMIT_DROPS_BURST",
            DEFAULT_RATE_LIMIT_DROPS_BURST,
        )?;
        let rate_limit_demo_pay_per_min = parse_u32_nonzero(
            vars,
            "RATE_LIMIT_DEMO_PAY_PER_MIN",
            DEFAULT_RATE_LIMIT_DEMO_PAY_PER_MIN,
        )?;
        let rate_limit_demo_pay_burst = parse_u32_nonzero(
            vars,
            "RATE_LIMIT_DEMO_PAY_BURST",
            DEFAULT_RATE_LIMIT_DEMO_PAY_BURST,
        )?;

        let fnn_buyer_rpc_url =
            parse_http_url_with_default(vars, "FNN_BUYER_RPC_URL", DEFAULT_FNN_BUYER_RPC_URL, false)?;
        let fnn_lsp_rpc_url =
            parse_http_url_with_default(vars, "FNN_LSP_RPC_URL", DEFAULT_FNN_LSP_RPC_URL, false)?;
        let fnn_seller_rpc_url = parse_http_url_with_default(
            vars,
            "FNN_SELLER_RPC_URL",
            DEFAULT_FNN_SELLER_RPC_URL,
            false,
        )?;
        let ckb_devnet_rpc_url = parse_http_url_with_default(
            vars,
            "CKB_DEVNET_RPC_URL",
            DEFAULT_CKB_DEVNET_RPC_URL,
            false,
        )?;

        let udt_type_script = parse_udt_type_script(vars)?;

        let database_url = vars
            .get("DATABASE_URL")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DATABASE_URL)
            .to_string();
        validate_sqlite_url(&database_url)?;

        let local_storage_dir = vars
            .get("LOCAL_STORAGE_DIR")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_LOCAL_STORAGE_DIR)
            .to_string();

        let r2_bucket = vars
            .get("R2_BUCKET")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let r2_endpoint = parse_optional_http_url(vars, "R2_ENDPOINT", is_production)?;
        let r2_public_origin = parse_optional_http_url(vars, "R2_PUBLIC_ORIGIN", is_production)?;
        let r2_access_key_id = first_nonempty_secret(vars, &["R2_ACCESS_KEY_ID", "AWS_ACCESS_KEY_ID"]);
        let r2_secret_access_key =
            first_nonempty_secret(vars, &["R2_SECRET_ACCESS_KEY", "AWS_SECRET_ACCESS_KEY"]);

        if is_production && storage_backend == StorageBackend::R2 {
            if r2_access_key_id
                .as_ref()
                .is_some_and(|v| v.as_str() == EXAMPLE_R2_ACCESS_KEY_ID)
            {
                return Err(ConfigError::Invalid {
                    key: "R2_ACCESS_KEY_ID",
                    reason: "example placeholder R2 access key is forbidden when KAGIDROP_ENV=production"
                        .to_string(),
                });
            }
            if r2_secret_access_key
                .as_ref()
                .is_some_and(|v| v.as_str() == EXAMPLE_R2_SECRET_ACCESS_KEY)
            {
                return Err(ConfigError::Invalid {
                    key: "R2_SECRET_ACCESS_KEY",
                    reason: "example placeholder R2 secret key is forbidden when KAGIDROP_ENV=production"
                        .to_string(),
                });
            }
        }

        if storage_backend == StorageBackend::R2 {
            if r2_bucket.is_none() {
                return Err(ConfigError::Missing("R2_BUCKET"));
            }
            if r2_endpoint.is_none() {
                return Err(ConfigError::Missing("R2_ENDPOINT"));
            }
            if r2_public_origin.is_none() {
                return Err(ConfigError::Missing("R2_PUBLIC_ORIGIN"));
            }
        }

        let demo_bootstrapper_enabled =
            parse_bool(vars, "DEMO_BOOTSTRAPPER_ENABLED", kagidrop_env != "test")?;

        Ok(Self {
            kagidrop_env,
            bind_addr,
            network_currency: currency.to_string(),
            storage_backend,
            rebalancer_mode,
            max_upload_bytes,
            can_reissue_enabled: parse_bool(vars, "ENABLE_HOLD_INVOICE_REISSUE", false)?,
            demo_bootstrapper_enabled,
            default_invoice_expiry_secs,
            settle_safety_margin_secs,
            blob_ttl_secs,
            rate_limit_drops_per_min,
            rate_limit_drops_burst,
            rate_limit_demo_pay_per_min,
            rate_limit_demo_pay_burst,
            fnn_buyer_rpc_url,
            fnn_lsp_rpc_url,
            fnn_seller_rpc_url,
            ckb_devnet_rpc_url,
            udt_type_script,
            database_url,
            local_storage_dir,
            r2_bucket,
            r2_endpoint,
            r2_public_origin,
            r2_access_key_id,
            r2_secret_access_key,
            worker_ed25519_privkey,
            expected_worker_pubkey_ed25519,
        })
    }

    #[must_use]
    pub fn to_public_dto(&self) -> PublicConfigDto {
        PublicConfigDto {
            max_upload_bytes: self.max_upload_bytes,
            rebalancer_mode: self.rebalancer_mode,
            can_reissue_enabled: self.can_reissue_enabled,
            network_currency: self.network_currency.clone(),
        }
    }
}

fn validate_sqlite_url(raw: &str) -> Result<(), ConfigError> {
    let Some(rest) = raw.strip_prefix("sqlite:") else {
        return Err(ConfigError::Invalid {
            key: "DATABASE_URL",
            reason: "expected a sqlite: connection URL".to_string(),
        });
    };
    let target_and_query = rest.strip_prefix("//").unwrap_or(rest);
    let (target, query) = match target_and_query.split_once('?') {
        Some((t, q)) => (t, Some(q)),
        None => (target_and_query, None),
    };
    let is_memory_query = query.is_some_and(|q| q.split('&').any(|pair| pair == "mode=memory"));
    if target.trim().is_empty() && !is_memory_query {
        return Err(ConfigError::Invalid {
            key: "DATABASE_URL",
            reason: "SQLite connection URL must specify a database path or :memory:".to_string(),
        });
    }
    Ok(())
}

fn first_nonempty_secret(vars: &HashMap<String, String>, keys: &[&str]) -> Option<Zeroizing<String>> {
    for key in keys {
        if let Some(val) = vars.get(*key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            return Some(Zeroizing::new(val.to_string()));
        }
    }
    None
}

fn default_udt_type_script() -> UdtTypeScript {
    UdtTypeScript {
        code_hash: "0x0000000000000000000000000000000000000000000000000000000000000000"
            .to_string(),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    }
}

fn parse_udt_type_script(vars: &HashMap<String, String>) -> Result<UdtTypeScript, ConfigError> {
    let Some(raw) = vars
        .get("UDT_TYPE_SCRIPT_JSON")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return Ok(default_udt_type_script());
    };

    let mut parsed: UdtTypeScript =
        serde_json::from_str(raw).map_err(|err| ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            reason: format!("expected valid UdtTypeScript JSON object: {err}"),
        })?;

    if !parsed.code_hash.starts_with("0x")
        || parsed.code_hash.len() != 66
        || !parsed.code_hash[2..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            reason: "code_hash must be 0x-prefixed 64 hex characters".to_string(),
        });
    }
    parsed.code_hash.make_ascii_lowercase();

    parsed.hash_type = parsed.hash_type.trim().to_string();
    if !matches!(
        parsed.hash_type.as_str(),
        "type" | "data" | "data1" | "data2"
    ) {
        return Err(ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            reason: "hash_type must be one of 'type', 'data', 'data1', or 'data2'".to_string(),
        });
    }
    if !parsed.args.starts_with("0x")
        || !parsed.args[2..].bytes().all(|b| b.is_ascii_hexdigit())
        || !(parsed.args.len() - 2).is_multiple_of(2)
    {
        return Err(ConfigError::Invalid {
            key: "UDT_TYPE_SCRIPT_JSON",
            reason: "args must be even-length 0x-prefixed hex".to_string(),
        });
    }
    parsed.args.make_ascii_lowercase();
    Ok(parsed)
}

fn parse_http_url_with_default(
    vars: &HashMap<String, String>,
    key: &'static str,
    default: &str,
    require_https: bool,
) -> Result<String, ConfigError> {
    let raw = vars
        .get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    validate_http_url(raw, key, require_https)
}

fn parse_optional_http_url(
    vars: &HashMap<String, String>,
    key: &'static str,
    require_https: bool,
) -> Result<Option<String>, ConfigError> {
    let Some(raw) = vars.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    validate_http_url(raw, key, require_https).map(Some)
}

fn validate_http_url(
    raw: &str,
    key: &'static str,
    require_https: bool,
) -> Result<String, ConfigError> {
    let parsed = Url::parse(raw).map_err(|err| ConfigError::Invalid {
        key,
        reason: format!("expected valid URL: {err}"),
    })?;
    let scheme = parsed.scheme();
    if require_https {
        if scheme != "https" {
            return Err(ConfigError::Invalid {
                key,
                reason: "must use https:// when KAGIDROP_ENV=production".to_string(),
            });
        }
    } else if scheme != "http" && scheme != "https" {
        return Err(ConfigError::Invalid {
            key,
            reason: format!("expected http:// or https:// URL, got '{scheme}'"),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ConfigError::Invalid {
            key,
            reason: "embedded credentials are not allowed in URL".to_string(),
        });
    }
    let Some(host) = parsed.host_str() else {
        return Err(ConfigError::Invalid {
            key,
            reason: "URL must include a hostname".to_string(),
        });
    };
    if host.is_empty() || host.contains('*') {
        return Err(ConfigError::Invalid {
            key,
            reason: "URL host must be non-empty and cannot contain wildcards".to_string(),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ConfigError::Invalid {
            key,
            reason: "URL must not contain query parameters or fragments".to_string(),
        });
    }
    Ok(raw.trim_end_matches('/').to_string())
}

fn decode_hex_32(raw: &str, key: &'static str) -> Result<Zeroizing<[u8; 32]>, ConfigError> {
    if raw.starts_with("0x") || raw.starts_with("0X") {
        return Err(ConfigError::Invalid {
            key,
            reason: "must be 64 lowercase hex characters without '0x' prefix".to_string(),
        });
    }
    if raw.len() != 64 {
        return Err(ConfigError::Invalid {
            key,
            reason: format!("expected 64 lowercase hex characters, got {}", raw.len()),
        });
    }
    if !raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(ConfigError::Invalid {
            key,
            reason: "must contain only lowercase hex characters (0-9, a-f)".to_string(),
        });
    }
    let mut buf = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(raw, buf.as_mut()).map_err(|err| ConfigError::Invalid {
        key,
        reason: format!("invalid hex: {err}"),
    })?;
    Ok(buf)
}

fn parse_u64_bounded(
    vars: &HashMap<String, String>,
    key: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let val = match vars.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => return Ok(default),
        Some(raw) => raw.parse::<u64>().map_err(|err| ConfigError::Invalid {
            key,
            reason: format!("expected unsigned integer: {err}"),
        })?,
    };
    if val < min || val > max {
        return Err(ConfigError::Invalid {
            key,
            reason: format!("must be within {min}..={max}, got {val}"),
        });
    }
    Ok(val)
}

fn parse_u32_nonzero(
    vars: &HashMap<String, String>,
    key: &'static str,
    default: u32,
) -> Result<u32, ConfigError> {
    let val = match vars.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => return Ok(default),
        Some(raw) => raw.parse::<u32>().map_err(|err| ConfigError::Invalid {
            key,
            reason: format!("expected unsigned integer: {err}"),
        })?,
    };
    if val == 0 {
        return Err(ConfigError::Invalid {
            key,
            reason: "must be >= 1".to_string(),
        });
    }
    Ok(val)
}

fn parse_bool(
    vars: &HashMap<String, String>,
    key: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    match vars
        .get(key)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") => Ok(default),
        Some("true") | Some("1") => Ok(true),
        Some("false") | Some("0") => Ok(false),
        Some(other) => Err(ConfigError::Invalid {
            key,
            reason: format!("expected true/false, got '{other}'"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn non_utf8_os_string() -> OsString {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800])
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xFF])
        }
    }

    fn base_valid_os_vars() -> Vec<(OsString, OsString)> {
        let priv_bytes = hex::decode(EXAMPLE_WORKER_PRIVKEY_HEX).expect("valid hex fixture");
        let priv_arr: [u8; 32] = priv_bytes.try_into().expect("32-byte fixture");
        let pubkey_hex = hex::encode(SigningKey::from_bytes(&priv_arr).verifying_key().to_bytes());
        vec![
            (
                OsString::from("FIBER_NETWORK_CURRENCY"),
                OsString::from("Fibt"),
            ),
            (
                OsString::from("WORKER_ED25519_PRIVKEY"),
                OsString::from(EXAMPLE_WORKER_PRIVKEY_HEX),
            ),
            (
                OsString::from("EXPECTED_WORKER_PUBKEY_ED25519"),
                OsString::from(pubkey_hex),
            ),
        ]
    }

    #[test]
    fn from_os_vars_rejects_non_utf8_known_kagidrop_key() {
        let mut vars_with_bad_db = base_valid_os_vars();
        vars_with_bad_db.push((OsString::from("DATABASE_URL"), non_utf8_os_string()));
        let err_db = AppConfig::from_os_vars(vars_with_bad_db)
            .expect_err("non-UTF-8 DATABASE_URL must fail closed");
        match err_db {
            ConfigError::Invalid { key, reason } => {
                assert_eq!(key, "DATABASE_URL");
                assert!(reason.contains("UTF-8"));
            }
            other => panic!("unexpected error variant: {other:?}"),
        }

        let mut vars_with_bad_secret = vec![(
            OsString::from("FIBER_NETWORK_CURRENCY"),
            OsString::from("Fibt"),
        )];
        vars_with_bad_secret.push((OsString::from("WORKER_ED25519_PRIVKEY"), non_utf8_os_string()));
        let err_secret = AppConfig::from_os_vars(vars_with_bad_secret)
            .expect_err("non-UTF-8 WORKER_ED25519_PRIVKEY must fail closed");
        match err_secret {
            ConfigError::Invalid { key, reason } => {
                assert_eq!(key, "WORKER_ED25519_PRIVKEY");
                assert!(reason.contains("UTF-8"));
                assert!(!reason.contains("D800"));
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[test]
    fn from_os_vars_ignores_unrelated_non_utf8_os_var() {
        let mut vars = base_valid_os_vars();
        vars.push((OsString::from("UNRELATED_SHELL_VAR"), non_utf8_os_string()));
        vars.push((non_utf8_os_string(), non_utf8_os_string()));

        let cfg = AppConfig::from_os_vars(vars)
            .expect("unrelated non-UTF-8 OS vars must not abort KagiDrop startup");
        assert_eq!(cfg.network_currency, "Fibt");
    }
}
