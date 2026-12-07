//! Typed `nervosnetwork/fiber:v0.10.1` JSON-RPC gateway (`AD-2`, `AD-3`, `AD-8`, `AD-9`).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::{
    AppConfig, DEFAULT_FINAL_EXPIRY_DELTA_MS, DEFAULT_MAX_FEE_RATE_PPM,
};
use crate::domain::crypto::{generate_random_bytes, sha256_hex};
use crate::domain::error::DomainError;
use crate::domain::models::{
    ChannelBalance, FiberInvoiceStatus, FiberPaymentStatus, HoldInvoiceCreated, HoldInvoiceParams,
    InvoiceState, NodeHealth, PaymentResult, UdtTypeScript,
};
use crate::domain::ports::FiberGateway;
use crate::domain::pricing::{LSP_FEE_PPM, PPM_DENOMINATOR};

const DEFAULT_RPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_RPC_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_RPC_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RPC_ERROR_BODY_BYTES: usize = 4_096;
const REBALANCE_INVOICE_EXPIRY_SECS: u64 = 300;
const REBALANCE_FEE_HEADROOM_BASE: u64 = 1_000;
const REBALANCE_POLL_TIMEOUT: Duration = Duration::from_secs(10);
const REBALANCE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MS_TO_SECS_THRESHOLD: u64 = 10_000_000_000;

/// Typed JSON-RPC client communicating with `fnn-buyer`, `fnn-lsp`, and `fnn-seller` (`v0.10.1`).
pub struct FnnRpcClient {
    http: reqwest::Client,
    buyer_rpc_url: String,
    lsp_rpc_url: String,
    seller_rpc_url: String,
    network_currency: String,
    udt_type_script: UdtTypeScript,
    request_seq: AtomicU64,
}

impl fmt::Debug for FnnRpcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnnRpcClient")
            .field("buyer_rpc_url", &self.buyer_rpc_url)
            .field("lsp_rpc_url", &self.lsp_rpc_url)
            .field("seller_rpc_url", &self.seller_rpc_url)
            .field("network_currency", &self.network_currency)
            .field("udt_type_script", &self.udt_type_script)
            .finish()
    }
}

impl FnnRpcClient {
    /// Constructs a new `FnnRpcClient` with bounded connect/request timeouts and proxy bypass.
    pub fn new(
        buyer_rpc_url: impl Into<String>,
        lsp_rpc_url: impl Into<String>,
        seller_rpc_url: impl Into<String>,
        network_currency: impl Into<String>,
        udt_type_script: UdtTypeScript,
    ) -> Result<Self, DomainError> {
        let network_currency = network_currency.into();
        if network_currency != "Fibt" {
            return Err(DomainError::Internal(format!(
                "refusing FnnRpcClient creation for non-devnet currency '{network_currency}'"
            )));
        }

        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(DEFAULT_RPC_CONNECT_TIMEOUT)
            .timeout(DEFAULT_RPC_REQUEST_TIMEOUT)
            .build()
            .map_err(|err| DomainError::Internal(format!("failed to build reqwest client: {err}")))?;

        Ok(Self {
            http,
            buyer_rpc_url: buyer_rpc_url.into(),
            lsp_rpc_url: lsp_rpc_url.into(),
            seller_rpc_url: seller_rpc_url.into(),
            network_currency,
            udt_type_script,
            request_seq: AtomicU64::new(1),
        })
    }

    /// Instantiates `FnnRpcClient` from validated startup `AppConfig`.
    pub fn from_app_config(config: &AppConfig) -> Result<Self, DomainError> {
        Self::new(
            config.fnn_buyer_rpc_url.clone(),
            config.fnn_lsp_rpc_url.clone(),
            config.fnn_seller_rpc_url.clone(),
            config.network_currency.clone(),
            config.udt_type_script.clone(),
        )
    }

    async fn call_rpc<P: Serialize, R: DeserializeOwned>(
        &self,
        node_name: &str,
        url: &str,
        method: &str,
        params: Vec<P>,
        timeout: Duration,
    ) -> Result<R, DomainError> {
        let id = self.request_seq.fetch_add(1, Ordering::Relaxed);
        let payload = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };

        let mut response = self
            .http
            .post(url)
            .timeout(timeout)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                let detail = redact_sensitive_text(&err.to_string());
                DomainError::UpstreamRpc(format!(
                    "[{node_name}] RPC '{method}' transport error: {detail}"
                ))
            })?;

        let status = response.status();
        if !status.is_success() {
            let mut body_buf = Vec::new();
            while let Ok(Some(chunk)) = response.chunk().await {
                let remaining = MAX_RPC_ERROR_BODY_BYTES.saturating_sub(body_buf.len());
                if remaining == 0 {
                    break;
                }
                let take = chunk.len().min(remaining);
                body_buf.extend_from_slice(&chunk[..take]);
                if body_buf.len() >= MAX_RPC_ERROR_BODY_BYTES {
                    break;
                }
            }
            let body_text = String::from_utf8_lossy(&body_buf);
            let detail = redact_sensitive_text(&body_text);
            return Err(DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' HTTP {}: {detail}",
                status.as_u16()
            )));
        }

        let mut obj: serde_json::Map<String, Value> = response.json().await.map_err(|err| {
            let detail = redact_sensitive_text(&err.to_string());
            if err.is_timeout() || err.is_connect() || err.is_body() {
                DomainError::UpstreamRpc(format!(
                    "[{node_name}] RPC '{method}' transport error: {detail}"
                ))
            } else {
                DomainError::UpstreamRpc(format!(
                    "[{node_name}] RPC '{method}' invalid JSON-RPC response: {detail}"
                ))
            }
        })?;

        if let Some(resp_id) = obj.get("id")
            && resp_id.as_u64() != Some(id)
        {
            return Err(DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' returned mismatched JSON-RPC id"
            )));
        }

        if let Some(err_obj) = obj.get("error").filter(|v| !v.is_null()) {
            let detail = redact_sensitive_text(&err_obj.to_string());
            return Err(DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' error: {detail}"
            )));
        }

        let result_val = obj.remove("result").ok_or_else(|| {
            DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' omitted 'result' field"
            ))
        })?;

        serde_json::from_value(result_val).map_err(|err| {
            let detail = redact_sensitive_text(&err.to_string());
            DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' invalid result shape: {detail}"
            ))
        })
    }

    async fn cancel_invoice_on_node(
        &self,
        node_name: &str,
        url: &str,
        payment_hash_hex: &str,
    ) -> Result<(), DomainError> {
        let payment_hash = normalize_hex_32_prefixed(payment_hash_hex, "payment_hash")?;
        let _: Value = self
            .call_rpc(
                node_name,
                url,
                "cancel_invoice",
                vec![PaymentHashRequest {
                    payment_hash: &payment_hash,
                }],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    async fn fetch_single_node_health(&self, node_name: &str, url: &str) -> NodeHealth {
        let result: Result<ListChannelsResponse, DomainError> = self
            .call_rpc(
                node_name,
                url,
                "list_channels",
                vec![serde_json::json!({})],
                HEALTH_RPC_TIMEOUT,
            )
            .await;

        match result {
            Ok(resp) => {
                let channels = resp
                    .channels
                    .into_iter()
                    .filter(|ch| is_ready_udt_channel(ch, &self.udt_type_script))
                    .filter_map(|ch| ch.into_channel_balance())
                    .collect();
                NodeHealth {
                    name: node_name.to_string(),
                    online: true,
                    channels,
                }
            }
            Err(err) => {
                let detail = redact_sensitive_text(&err.to_string());
                tracing::warn!(node = node_name, error = %detail, "fnn node_health check failed");
                NodeHealth {
                    name: node_name.to_string(),
                    online: false,
                    channels: Vec::new(),
                }
            }
        }
    }
}

#[async_trait]
impl FiberGateway for FnnRpcClient {
    async fn seller_new_hold_invoice(
        &self,
        params: HoldInvoiceParams,
    ) -> Result<HoldInvoiceCreated, DomainError> {
        if self.network_currency != "Fibt" {
            return Err(DomainError::Internal(
                "Hold Invoice creation forbidden outside 'Fibt' devnet".to_string(),
            ));
        }
        if params.amount_udt_base == 0 {
            return Err(DomainError::InvalidPrice(
                "Hold Invoice amount_udt_base must be >= 1".to_string(),
            ));
        }
        if params.expiry_secs == 0 {
            return Err(DomainError::InvalidInput(
                "Hold Invoice expiry_secs must be >= 1".to_string(),
            ));
        }
        if params.final_expiry_delta_ms < DEFAULT_FINAL_EXPIRY_DELTA_MS {
            return Err(DomainError::Internal(format!(
                "Hold Invoice final_expiry_delta_ms must be >= {DEFAULT_FINAL_EXPIRY_DELTA_MS} ms (16h min)"
            )));
        }

        let payment_hash = normalize_hex_32_prefixed(&params.payment_hash_hex, "payment_hash")?;
        // Dedicated struct intentionally omits `payment_preimage` so Fiber v0.10.1 creates a Hold Invoice.
        let req = NewHoldInvoiceRequest {
            amount: to_hex_u64(params.amount_udt_base),
            currency: &self.network_currency,
            description: &params.description,
            payment_hash: &payment_hash,
            hash_algorithm: "sha256",
            expiry: to_hex_u64(params.expiry_secs),
            final_expiry_delta: to_hex_u64(params.final_expiry_delta_ms),
            udt_type_script: &params.udt_type_script,
        };

        let resp: NewInvoiceResponse = self
            .call_rpc(
                "fnn-seller",
                &self.seller_rpc_url,
                "new_invoice",
                vec![req],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        let hold_invoice = resp.invoice_address.trim().to_string();
        if hold_invoice.is_empty() {
            return Err(DomainError::UpstreamRpc(
                "[fnn-seller] new_invoice returned empty invoice_address".to_string(),
            ));
        }

        Ok(HoldInvoiceCreated { hold_invoice })
    }

    async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
        let payment_hash = normalize_hex_32_prefixed(payment_hash_hex, "payment_hash")?;
        let resp: Value = self
            .call_rpc(
                "fnn-seller",
                &self.seller_rpc_url,
                "get_invoice",
                vec![PaymentHashRequest {
                    payment_hash: &payment_hash,
                }],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        parse_invoice_state(&resp)
    }

    async fn seller_settle_invoice(
        &self,
        payment_hash_hex: &str,
        preimage: &Zeroizing<[u8; 32]>,
    ) -> Result<(), DomainError> {
        let payment_hash = normalize_hex_32_prefixed(payment_hash_hex, "payment_hash")?;
        let payment_preimage = Zeroizing::new(format!("0x{}", hex::encode(**preimage)));
        let req = SettleInvoiceRequest {
            payment_hash: &payment_hash,
            payment_preimage: payment_preimage.as_str(),
        };

        let _: Value = self
            .call_rpc(
                "fnn-seller",
                &self.seller_rpc_url,
                "settle_invoice",
                vec![req],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        Ok(())
    }

    async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
        self.cancel_invoice_on_node("fnn-seller", &self.seller_rpc_url, payment_hash_hex)
            .await
    }

    async fn buyer_send_payment(
        &self,
        invoice: &str,
        max_fee_amount: u64,
        max_fee_rate: u64,
    ) -> Result<PaymentResult, DomainError> {
        let invoice = invoice.trim();
        if invoice.is_empty() {
            return Err(DomainError::InvalidInput(
                "send_payment invoice must be non-empty".to_string(),
            ));
        }

        let max_fee_amount_hex = to_hex_u64(max_fee_amount);
        let max_fee_rate_hex = to_hex_u64(max_fee_rate);
        let req = SendPaymentRequest {
            invoice,
            max_fee_amount: &max_fee_amount_hex,
            max_fee_rate: &max_fee_rate_hex,
        };

        let resp: Value = self
            .call_rpc(
                "fnn-buyer",
                &self.buyer_rpc_url,
                "send_payment",
                vec![req],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        parse_payment_result(&resp)
    }

    async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
        let payment_hash = normalize_hex_32_prefixed(payment_hash_hex, "payment_hash")?;
        let resp: Value = self
            .call_rpc(
                "fnn-buyer",
                &self.buyer_rpc_url,
                "get_payment",
                vec![PaymentHashRequest {
                    payment_hash: &payment_hash,
                }],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        parse_payment_result(&resp)
    }

    async fn node_health(&self) -> Vec<NodeHealth> {
        let (buyer, lsp, seller) = tokio::join!(
            self.fetch_single_node_health("Buyer", &self.buyer_rpc_url),
            self.fetch_single_node_health("KagiDrop_LSP", &self.lsp_rpc_url),
            self.fetch_single_node_health("Seller", &self.seller_rpc_url),
        );
        vec![buyer, lsp, seller]
    }

    async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
        if self.network_currency != "Fibt" {
            return Err(DomainError::Internal(
                "rebalance forbidden outside 'Fibt' devnet".to_string(),
            ));
        }
        if amount_udt_base == 0 {
            return Err(DomainError::InvalidInput(
                "rebalance amount_udt_base must be >= 1".to_string(),
            ));
        }

        let preimage = generate_random_bytes::<32>()?;
        let payment_hash = format!("0x{}", sha256_hex(&*preimage));
        let payment_preimage = Zeroizing::new(format!("0x{}", hex::encode(*preimage)));

        let inv_req = NewRegularInvoiceRequest {
            amount: to_hex_u64(amount_udt_base),
            currency: &self.network_currency,
            description: "KagiDrop circular reverse rebalance",
            payment_hash: &payment_hash,
            payment_preimage: payment_preimage.as_str(),
            hash_algorithm: "sha256",
            expiry: to_hex_u64(REBALANCE_INVOICE_EXPIRY_SECS),
            final_expiry_delta: to_hex_u64(DEFAULT_FINAL_EXPIRY_DELTA_MS),
            udt_type_script: &self.udt_type_script,
        };

        let inv_resp: NewInvoiceResponse = self
            .call_rpc(
                "fnn-buyer",
                &self.buyer_rpc_url,
                "new_invoice",
                vec![inv_req],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await?;

        let invoice_addr = inv_resp.invoice_address.trim();
        if invoice_addr.is_empty() {
            return Err(DomainError::UpstreamRpc(
                "[fnn-buyer] rebalance new_invoice returned empty invoice_address".to_string(),
            ));
        }

        let fee_u128 = (u128::from(amount_udt_base) * u128::from(LSP_FEE_PPM))
            .div_ceil(u128::from(PPM_DENOMINATOR));
        let max_fee_amount = u64::try_from(fee_u128)
            .unwrap_or(u64::MAX)
            .saturating_add(REBALANCE_FEE_HEADROOM_BASE);
        let max_fee_amount_hex = to_hex_u64(max_fee_amount);
        let max_fee_rate_hex = to_hex_u64(DEFAULT_MAX_FEE_RATE_PPM);

        let pay_req = SendPaymentRequest {
            invoice: invoice_addr,
            max_fee_amount: &max_fee_amount_hex,
            max_fee_rate: &max_fee_rate_hex,
        };

        let pay_resp: Value = match self
            .call_rpc(
                "fnn-seller",
                &self.seller_rpc_url,
                "send_payment",
                vec![pay_req],
                DEFAULT_RPC_REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let _ = self
                    .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                    .await;
                return Err(err);
            }
        };

        let mut parsed = match parse_payment_result(&pay_resp) {
            Ok(p) => p,
            Err(err) => {
                let _ = self
                    .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                    .await;
                return Err(err);
            }
        };

        let deadline = Instant::now() + REBALANCE_POLL_TIMEOUT;
        while parsed.status == FiberPaymentStatus::Inflight {
            if Instant::now() >= deadline {
                let _ = self
                    .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                    .await;
                if let Ok(final_resp) = self
                    .call_rpc::<_, Value>(
                        "fnn-seller",
                        &self.seller_rpc_url,
                        "get_payment",
                        vec![PaymentHashRequest {
                            payment_hash: &payment_hash,
                        }],
                        DEFAULT_RPC_REQUEST_TIMEOUT,
                    )
                    .await
                    && let Ok(final_parsed) = parse_payment_result(&final_resp)
                    && final_parsed.status == FiberPaymentStatus::Success
                {
                    return Ok(());
                }
                return Err(DomainError::UpstreamRpc(
                    "[fnn-seller] circular reverse rebalance timed out while payment still inflight"
                        .to_string(),
                ));
            }
            tokio::time::sleep(REBALANCE_POLL_INTERVAL).await;
            let poll_resp: Value = match self
                .call_rpc(
                    "fnn-seller",
                    &self.seller_rpc_url,
                    "get_payment",
                    vec![PaymentHashRequest {
                        payment_hash: &payment_hash,
                    }],
                    DEFAULT_RPC_REQUEST_TIMEOUT,
                )
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    let _ = self
                        .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                        .await;
                    return Err(err);
                }
            };
            parsed = match parse_payment_result(&poll_resp) {
                Ok(p) => p,
                Err(err) => {
                    let _ = self
                        .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                        .await;
                    return Err(err);
                }
            };
        }

        if parsed.status == FiberPaymentStatus::Failed {
            let _ = self
                .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                .await;
            return Err(DomainError::UpstreamRpc(
                "[fnn-seller] circular reverse rebalance payment failed".to_string(),
            ));
        }

        Ok(())
    }
}

#[derive(Serialize)]
struct JsonRpcRequest<'a, P> {
    jsonrpc: &'a str,
    id: u64,
    method: &'a str,
    params: Vec<P>,
}

#[derive(Serialize)]
struct NewHoldInvoiceRequest<'a> {
    amount: String,
    currency: &'a str,
    description: &'a str,
    payment_hash: &'a str,
    hash_algorithm: &'a str,
    expiry: String,
    final_expiry_delta: String,
    udt_type_script: &'a UdtTypeScript,
}

#[derive(Serialize)]
struct NewRegularInvoiceRequest<'a> {
    amount: String,
    currency: &'a str,
    description: &'a str,
    payment_hash: &'a str,
    payment_preimage: &'a str,
    hash_algorithm: &'a str,
    expiry: String,
    final_expiry_delta: String,
    udt_type_script: &'a UdtTypeScript,
}

#[derive(Deserialize)]
struct NewInvoiceResponse {
    invoice_address: String,
}

#[derive(Serialize)]
struct PaymentHashRequest<'a> {
    payment_hash: &'a str,
}

#[derive(Serialize)]
struct SettleInvoiceRequest<'a> {
    payment_hash: &'a str,
    payment_preimage: &'a str,
}

#[derive(Serialize)]
struct SendPaymentRequest<'a> {
    invoice: &'a str,
    max_fee_amount: &'a str,
    max_fee_rate: &'a str,
}

#[derive(Deserialize, Default)]
struct ListChannelsResponse {
    #[serde(default)]
    channels: Vec<RawFiberChannel>,
}

#[derive(Deserialize)]
struct RawPendingTlc {
    amount: Option<Value>,
}

#[derive(Deserialize)]
struct RawFiberChannel {
    channel_id: Option<String>,
    state: Option<Value>,
    local_balance: Option<Value>,
    remote_balance: Option<Value>,
    pending_tlcs: Option<Vec<RawPendingTlc>>,
    funding_udt_type_script: Option<RawUdtTypeScript>,
    udt_type_script: Option<RawUdtTypeScript>,
}

#[derive(Deserialize)]
struct RawUdtTypeScript {
    code_hash: Option<String>,
    hash_type: Option<String>,
    args: Option<String>,
}

impl RawFiberChannel {
    fn into_channel_balance(self) -> Option<ChannelBalance> {
        let channel_id = self.channel_id?.trim().to_string();
        if channel_id.is_empty() {
            return None;
        }
        let local_balance_base = parse_value_u64(self.local_balance.as_ref()?)?;
        let remote_balance_base = parse_value_u64(self.remote_balance.as_ref()?)?;
        let pending_tlc_sum = self
            .pending_tlcs
            .unwrap_or_default()
            .into_iter()
            .filter_map(|tlc| tlc.amount.as_ref().and_then(parse_value_u64))
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        let capacity_base = local_balance_base
            .saturating_add(remote_balance_base)
            .saturating_add(pending_tlc_sum);
        Some(ChannelBalance {
            channel_id,
            local_balance_base,
            remote_balance_base,
            capacity_base,
        })
    }
}

fn is_ready_udt_channel(channel: &RawFiberChannel, expected_udt: &UdtTypeScript) -> bool {
    let Some(state_val) = &channel.state else {
        return false;
    };
    let state_name = match state_val {
        Value::String(s) => s.as_str(),
        Value::Object(map) => map
            .get("state_name")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        _ => "",
    };
    if !matches!(state_name, "ChannelReady" | "CHANNEL_READY") {
        return false;
    }

    let script = channel
        .funding_udt_type_script
        .as_ref()
        .or(channel.udt_type_script.as_ref());
    match script {
        None => false,
        Some(raw) => {
            raw.code_hash
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.code_hash))
                && raw
                    .hash_type
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.hash_type))
                && raw
                    .args
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&expected_udt.args))
        }
    }
}

fn to_hex_u64(val: u64) -> String {
    format!("0x{val:x}")
}

fn normalize_hex_32_prefixed(raw: &str, label: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DomainError::InvalidInput(format!(
            "{label} must be 64 hex characters (optional 0x prefix)"
        )));
    }
    Ok(format!("0x{}", stripped.to_ascii_lowercase()))
}

fn normalize_hex_32_unprefixed(raw: &str, label: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DomainError::UpstreamRpc(format!(
            "{label} must be 64 hex characters"
        )));
    }
    Ok(stripped.to_ascii_lowercase())
}

fn parse_value_u64(val: &Value) -> Option<u64> {
    match val {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(hex_part) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                if hex_part.is_empty() {
                    return None;
                }
                u64::from_str_radix(hex_part, 16).ok()
            } else {
                trimmed.parse::<u64>().ok()
            }
        }
        _ => None,
    }
}

fn normalize_timestamp_secs(raw: u64) -> Option<i64> {
    if raw == 0 {
        return None;
    }
    let secs = if raw >= MS_TO_SECS_THRESHOLD {
        raw / 1_000
    } else {
        raw
    };
    if secs == 0 {
        return None;
    }
    i64::try_from(secs).ok()
}

fn extract_tlc_expiry_unix(val: &Value) -> Option<i64> {
    let direct_candidates = [
        val.get("tlc_expiry_unix"),
        val.get("tlc_expiry"),
        val.pointer("/invoice/tlc_expiry_unix"),
        val.pointer("/invoice/tlc_expiry"),
    ];
    for candidate in direct_candidates.into_iter().flatten() {
        if let Some(raw) = parse_value_u64(candidate)
            && let Some(secs) = normalize_timestamp_secs(raw)
        {
            return Some(secs);
        }
    }

    let tlc_arrays = [val.get("tlcs"), val.pointer("/invoice/tlcs")];
    let mut min_secs: Option<i64> = None;
    for arr in tlc_arrays.into_iter().flatten().filter_map(Value::as_array) {
        for tlc in arr {
            let expiry_val = tlc
                .get("expiry")
                .and_then(parse_value_u64)
                .or_else(|| tlc.get("expiry_ms").and_then(parse_value_u64));
            if let Some(raw) = expiry_val
                && let Some(secs) = normalize_timestamp_secs(raw)
            {
                min_secs = Some(match min_secs {
                    Some(prev) => prev.min(secs),
                    None => secs,
                });
            }
        }
    }
    min_secs
}

fn parse_invoice_state(val: &Value) -> Result<InvoiceState, DomainError> {
    let raw_status = val
        .get("status")
        .and_then(Value::as_str)
        .or_else(|| val.pointer("/invoice/status").and_then(Value::as_str))
        .ok_or_else(|| {
            DomainError::UpstreamRpc("[fnn-seller] get_invoice missing status field".to_string())
        })?;

    let status = match raw_status {
        "Open" => FiberInvoiceStatus::Open,
        "Received" => FiberInvoiceStatus::Received,
        "Paid" | "Settled" => FiberInvoiceStatus::Paid,
        "Cancelled" | "Canceled" => FiberInvoiceStatus::Cancelled,
        "Expired" => FiberInvoiceStatus::Expired,
        other => {
            return Err(DomainError::UpstreamRpc(format!(
                "[fnn-seller] unrecognized get_invoice status '{other}'"
            )));
        }
    };

    Ok(InvoiceState {
        status,
        tlc_expiry_unix: extract_tlc_expiry_unix(val),
    })
}

fn parse_payment_result(val: &Value) -> Result<PaymentResult, DomainError> {
    let raw_status = val
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DomainError::UpstreamRpc("[fnn-buyer] payment response missing status".to_string())
        })?;

    let status = match raw_status {
        "Created" | "Sending" | "Inflight" => FiberPaymentStatus::Inflight,
        "Success" => FiberPaymentStatus::Success,
        "Failed" => FiberPaymentStatus::Failed,
        other => {
            return Err(DomainError::UpstreamRpc(format!(
                "[fnn-buyer] unrecognized payment status '{other}'"
            )));
        }
    };

    let fee_base = val.get("fee").and_then(parse_value_u64);
    let payment_preimage_hex = match val.get("payment_preimage").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => {
            Some(normalize_hex_32_unprefixed(raw, "payment_preimage")?)
        }
        _ => None,
    };

    Ok(PaymentResult {
        status,
        fee_base,
        payment_preimage_hex,
    })
}
