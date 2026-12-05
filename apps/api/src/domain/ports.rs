//! Hexagonal output ports isolating all infrastructure and Emergency Cut seams (`AD-1`).

use std::pin::Pin;

use async_trait::async_trait;
use tokio::io::AsyncRead;
use zeroize::Zeroizing;

use crate::domain::error::DomainError;
use crate::domain::models::{
    DropId, DropRecord, DropStatus, HoldInvoiceCreated, HoldInvoiceParams, InvoiceState,
    NodeHealth, PaymentResult, StoredBlobRef, TelemetryCounters,
};

pub type BlobReader = Pin<Box<dyn AsyncRead + Send>>;

/// Streamed blob payload returned by `BlobStore` for Cut #1 (`STORAGE_BACKEND=local`).
pub struct BlobStream {
    pub reader: BlobReader,
    pub content_type: String,
    pub content_length: Option<u64>,
}

/// Atomic telemetry counter increment bundled into `DropRepository::cas_transition` (`AD-9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterDelta {
    None,
    Settled { fee_base_delta: u64 },
    AutoRefund,
}

/// Object storage port (`r2_store` vs. Emergency Cut #1 `local_store`).
#[async_trait]
pub trait BlobStore: Send + Sync {
    async fn put_ciphertext(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError>;

    async fn put_preview(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<StoredBlobRef, DomainError>;

    async fn open_preview(
        &self,
        drop_id: &DropId,
        object_key: &str,
        content_type: &str,
    ) -> Result<BlobStream, DomainError>;

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError>;

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError>;

    fn public_preview_url(&self, drop_id: &DropId, object_key: &str) -> String;

    fn public_ciphertext_url(&self, drop_id: &DropId, object_key: &str) -> String;
}

/// Nervos Fiber (`fnn`) JSON-RPC gateway port (`AD-2`, `AD-3`).
#[async_trait]
pub trait FiberGateway: Send + Sync {
    async fn seller_new_hold_invoice(
        &self,
        params: HoldInvoiceParams,
    ) -> Result<HoldInvoiceCreated, DomainError>;

    async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError>;

    async fn seller_settle_invoice(
        &self,
        payment_hash_hex: &str,
        preimage: &Zeroizing<[u8; 32]>,
    ) -> Result<(), DomainError>;

    async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError>;

    async fn buyer_send_payment(
        &self,
        invoice: &str,
        max_fee_amount: u64,
        max_fee_rate: u64,
    ) -> Result<PaymentResult, DomainError>;

    async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError>;

    async fn node_health(&self) -> Vec<NodeHealth>;

    async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError>;
}

/// SQLite persistence port with single-writer Compare-And-Swap semantics (`AD-7`, `AD-9`).
#[async_trait]
pub trait DropRepository: Send + Sync {
    async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError>;

    async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError>;

    async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError>;

    async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError>;

    async fn cas_transition(
        &self,
        drop_id: &DropId,
        expected_from: &[DropStatus],
        new_status: DropStatus,
        settled_preimage_hex: Option<&str>,
        counter_delta: CounterDelta,
        updated_at: i64,
    ) -> Result<bool, DomainError>;

    async fn update_reissued_invoice(
        &self,
        drop_id: &DropId,
        hold_invoice: &str,
        manifest_json: &str,
        expiry_unix: i64,
        updated_at: i64,
    ) -> Result<bool, DomainError>;

    async fn update_rebalance_status(
        &self,
        status: &str,
        last_rebalance_unix: Option<i64>,
        updated_at: i64,
    ) -> Result<(), DomainError>;

    async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError>;

    async fn purge_expired_drops(&self, cutoff_created_at: i64) -> Result<Vec<DropId>, DomainError>;
}

/// Volatile RAM-only vault holding unrevealed `K` and `withhold_settle` flags (`AD-6`).
#[async_trait]
pub trait PreimageVault: Send + Sync {
    async fn insert(&self, drop_id: &DropId, preimage: Zeroizing<[u8; 32]>);

    async fn get(&self, drop_id: &DropId) -> Option<Zeroizing<[u8; 32]>>;

    /// Removes both unrevealed `K` and any `withhold_settle` flag for `drop_id`.
    async fn remove(&self, drop_id: &DropId);

    async fn set_withhold_settle(&self, drop_id: &DropId, withhold: bool);

    async fn is_withhold_settle(&self, drop_id: &DropId) -> bool;
}
