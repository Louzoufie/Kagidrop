//! Startup configuration loader enforcing Mode B devnet and Ed25519 key invariants (`AD-1`, `AD-2`, `AD-5`).

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;

use ed25519_dalek::SigningKey;
use serde::Serialize;
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::domain::models::{RebalancerMode, StorageBackend};

pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 262_144_000;
pub const DEFAULT_INVOICE_EXPIRY_SECS: u64 = 86_400;
pub const DEFAULT_SETTLE_SAFETY_MARGIN_SECS: u64 = 300;
pub const DEFAULT_BLOB_TTL_SECS: u64 = 604_800;
pub const DEFAULT_RATE_LIMIT_DROPS_PER_MIN: u32 = 10;
pub const DEFAULT_RATE_LIMIT_DROPS_BURST: u32 = 5;
pub const DEFAULT_RATE_LIMIT_DEMO_PAY_PER_MIN: u32 = 30;
pub const DEFAULT_RATE_LIMIT_DEMO_PAY_BURST: u32 = 10;
pub const DEFAULT_BIND_ADDR: &str = "0.0.0.0:8080";
pub const MAX_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub const MAX_SAFE_DURATION_SECS: u64 = (i64::MAX as u64) / 2;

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
    pub bind_addr: String,
    pub network_currency: String,
    pub storage_backend: StorageBackend,
    pub rebalancer_mode: RebalancerMode,
    pub max_upload_bytes: u64,
    pub can_reissue_enabled: bool,
    pub default_invoice_expiry_secs: u64,
    pub settle_safety_margin_secs: u64,
    pub blob_ttl_secs: u64,
    pub rate_limit_drops_per_min: u32,
    pub rate_limit_drops_burst: u32,
    pub rate_limit_demo_pay_per_min: u32,
    pub rate_limit_demo_pay_burst: u32,
    pub worker_ed25519_privkey: Zeroizing<[u8; 32]>,
    pub expected_worker_pubkey_ed25519: String,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("bind_addr", &self.bind_addr)
            .field("network_currency", &self.network_currency)
            .field("storage_backend", &self.storage_backend)
            .field("rebalancer_mode", &self.rebalancer_mode)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("can_reissue_enabled", &self.can_reissue_enabled)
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
        let mut env_map: HashMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let res = Self::from_map(&env_map);
        if let Some(privkey) = env_map.get_mut("WORKER_ED25519_PRIVKEY") {
            privkey.zeroize();
        }
        res
    }

    /// Parses and validates configuration from an explicit map (testable without global env mutation).
    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self, ConfigError> {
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
            MAX_SAFE_DURATION_SECS,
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

        Ok(Self {
            bind_addr,
            network_currency: currency.to_string(),
            storage_backend,
            rebalancer_mode,
            max_upload_bytes,
            can_reissue_enabled: parse_bool(vars, "ENABLE_HOLD_INVOICE_REISSUE", false)?,
            default_invoice_expiry_secs,
            settle_safety_margin_secs,
            blob_ttl_secs,
            rate_limit_drops_per_min,
            rate_limit_drops_burst,
            rate_limit_demo_pay_per_min,
            rate_limit_demo_pay_burst,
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
