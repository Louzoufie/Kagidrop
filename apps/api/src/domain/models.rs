//! Canonical domain models and value types for KagiDrop MVP.

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use ulid::Ulid;

/// Canonical drop identifier formatted as `kd_<ULID>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct DropId(String);

impl DropId {
    /// Generates a new sortable `kd_<ULID>` identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(format!("kd_{}", Ulid::generate()))
    }

    /// Parses and canonicalizes a `kd_<ULID>` identifier string.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some(ulid_part) = raw.strip_prefix("kd_") else {
            return Err("drop_id must start with 'kd_'".to_string());
        };
        let ulid =
            Ulid::from_string(ulid_part).map_err(|err| format!("invalid ULID in drop_id: {err}"))?;
        Ok(Self(format!("kd_{ulid}")))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DropId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl Default for DropId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DropId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lifecycle state of an Atomic Drop stored in SQLite (`AD-6`, `AD-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DropStatus {
    Pending,
    Held,
    Settled,
    Cancelled,
    Expired,
}

/// Supported deliverable formats in KagiDrop MVP (`AD-4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileType {
    Png,
    Jpeg,
    Webp,
    Zip,
}

/// Emergency Cut #1 storage backend switch (`AD-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    R2,
    Local,
}

/// Emergency Cut #2 liquidity rebalancer mode switch (`AD-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RebalancerMode {
    Auto,
    Manual,
}

/// Regular file entry inside a ZIP archive manifest (`AD-5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipEntryMeta {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Canonical RFC 8785 JCS Attestation Manifest (`AD-5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestationManifest {
    pub version: String,
    pub drop_id: String,
    pub file_type: FileType,
    pub filename: String,
    pub plaintext_size_bytes: u64,
    pub plaintext_sha256: String,
    pub ciphertext_sha256: String,
    pub preview_sha256: String,
    pub payment_hash: String,
    pub hash_algorithm: String,
    pub udt_amount: String,
    pub expiry_unix: i64,
    pub zip_entries_count: u64,
    pub zip_entries: Vec<ZipEntryMeta>,
    pub worker_pubkey_ed25519: String,
    pub worker_signature: String,
}

/// Persisted drop record (`AD-6`, `AD-7`). Never stores `#s` or unrevealed `K`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropRecord {
    pub drop_id: DropId,
    pub is_demo: bool,
    pub status: DropStatus,
    pub payment_hash: String,
    pub hold_invoice: String,
    pub seller_token_hash: String,
    pub net_udt_base: String,
    pub fee_base: String,
    pub buyer_total_base: String,
    pub manifest_json: String,
    pub preview_object_key: String,
    pub preview_content_type: String,
    pub ciphertext_object_key: String,
    pub settled_preimage_hex: Option<String>,
    pub expiry_unix: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Persistent non-rebalance dashboard KPIs (`AD-9`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryCounters {
    pub cumulative_lsp_fees_base: String,
    pub settled_drops_count: i64,
    pub auto_refunds_count: i64,
    pub last_rebalance_unix: Option<i64>,
    pub last_rebalance_status: String,
    pub updated_at: i64,
}

/// Reference to stored ciphertext and preview objects returned by `BlobStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBlobRef {
    pub object_key: String,
    pub public_url: String,
    pub content_type: String,
}

/// CKB UDT type script passed to `nervos/fiber:0.10.1` `new_invoice` (`AD-2`, `AD-3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdtTypeScript {
    pub code_hash: String,
    pub hash_type: String,
    pub args: String,
}

/// Parameters for creating a Fiber `v0.10.1` Hold Invoice (`AD-3`, Decision 2A).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldInvoiceParams {
    pub amount_udt_base: u64,
    pub payment_hash_hex: String,
    pub description: String,
    pub expiry_secs: u64,
    /// Minimum expiry delta before final TLC expiry in milliseconds (`>= 57_600_000`, i.e. `0x36ee800`).
    pub final_expiry_delta_ms: u64,
    pub udt_type_script: UdtTypeScript,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldInvoiceCreated {
    pub hold_invoice: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FiberInvoiceStatus {
    Open,
    Received,
    Paid,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvoiceState {
    pub status: FiberInvoiceStatus,
    pub tlc_expiry_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FiberPaymentStatus {
    Inflight,
    Success,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentResult {
    pub status: FiberPaymentStatus,
    pub fee_base: Option<u64>,
    pub payment_preimage_hex: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelBalance {
    pub channel_id: String,
    pub local_balance_base: u64,
    pub remote_balance_base: u64,
    pub capacity_base: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeHealth {
    pub name: String,
    pub online: bool,
    pub channels: Vec<ChannelBalance>,
}
