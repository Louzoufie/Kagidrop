//! Typed `nervosnetwork/fiber:v0.10.1` JSON-RPC gateway (`AD-2`, `AD-3`, `AD-8`, `AD-9`).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::OnceCell;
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
const MAX_RPC_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const REBALANCE_INVOICE_EXPIRY_SECS: u64 = 300;
const REBALANCE_FEE_HEADROOM_BASE: u64 = 1_000;
const REBALANCE_POLL_TIMEOUT: Duration = Duration::from_secs(10);
const REBALANCE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MIN_REBALANCE_TRANCHE_UDT_BASE: u64 = 1_000_000;
const MAX_REBALANCE_TRANCHE_ATTEMPTS: usize = 12;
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
    lsp_pubkey_cache: OnceCell<String>,
}

impl fmt::Debug for FnnRpcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnnRpcClient")
            .field("buyer_rpc_url", &redact_sensitive_text(&self.buyer_rpc_url))
            .field("lsp_rpc_url", &redact_sensitive_text(&self.lsp_rpc_url))
            .field("seller_rpc_url", &redact_sensitive_text(&self.seller_rpc_url))
            .field("network_currency", &self.network_currency)
            .field("udt_type_script", &self.udt_type_script)
            .finish()
    }
}

fn validate_rpc_url(label: &str, raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed).map_err(|err| {
        DomainError::Internal(format!(
            "invalid {label} RPC URL: {}",
            redact_sensitive_text(&err.to_string())
        ))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(DomainError::Internal(format!(
            "invalid {label} RPC URL scheme '{}': expected http or https",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DomainError::Internal(format!(
            "refusing {label} RPC URL containing embedded userinfo credentials"
        )));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(DomainError::Internal(format!(
            "refusing {label} RPC URL containing query string or fragment"
        )));
    }
    Ok(trimmed.to_string())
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

        let buyer_rpc_url = validate_rpc_url("buyer", &buyer_rpc_url.into())?;
        let lsp_rpc_url = validate_rpc_url("lsp", &lsp_rpc_url.into())?;
        let seller_rpc_url = validate_rpc_url("seller", &seller_rpc_url.into())?;

        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(DEFAULT_RPC_CONNECT_TIMEOUT)
            .timeout(DEFAULT_RPC_REQUEST_TIMEOUT)
            .build()
            .map_err(|err| DomainError::Internal(format!("failed to build reqwest client: {err}")))?;

        Ok(Self {
            http,
            buyer_rpc_url,
            lsp_rpc_url,
            seller_rpc_url,
            network_currency,
            udt_type_script,
            request_seq: AtomicU64::new(1),
            lsp_pubkey_cache: OnceCell::new(),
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

        let mut body_buf = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| {
            let detail = redact_sensitive_text(&err.to_string());
            DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' transport error: {detail}"
            ))
        })? {
            if body_buf.len().saturating_add(chunk.len()) > MAX_RPC_RESPONSE_BYTES {
                return Err(DomainError::UpstreamRpc(format!(
                    "[{node_name}] RPC '{method}' response body exceeded {MAX_RPC_RESPONSE_BYTES} byte cap"
                )));
            }
            body_buf.extend_from_slice(&chunk);
        }

        let mut obj: serde_json::Map<String, Value> = serde_json::from_slice(&body_buf).map_err(|err| {
            let detail = redact_sensitive_text(&err.to_string());
            DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' invalid JSON-RPC response: {detail}"
            ))
        })?;

        if let Some(resp_id) = obj.get("id")
            && resp_id.as_u64() != Some(id)
        {
            return Err(DomainError::UpstreamRpc(format!(
                "[{node_name}] RPC '{method}' returned mismatched JSON-RPC id"
            )));
        }

        if let Some(err_obj) = obj.get("error").filter(|v| !v.is_null()) {
            let mut detail = redact_sensitive_text(&err_obj.to_string());
            if detail.len() > MAX_RPC_ERROR_BODY_BYTES {
                let mut end = MAX_RPC_ERROR_BODY_BYTES;
                while !detail.is_char_boundary(end) {
                    end -= 1;
                }
                detail.truncate(end);
                detail.push_str("...[truncated]");
            }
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

    async fn cancel_invoice_on_node_with_timeout(
        &self,
        node_name: &str,
        url: &str,
        payment_hash_hex: &str,
        timeout: Duration,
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
                timeout,
            )
            .await?;
        Ok(())
    }

    async fn cancel_invoice_on_node(
        &self,
        node_name: &str,
        url: &str,
        payment_hash_hex: &str,
    ) -> Result<(), DomainError> {
        self.cancel_invoice_on_node_with_timeout(
            node_name,
            url,
            payment_hash_hex,
            DEFAULT_RPC_REQUEST_TIMEOUT,
        )
        .await
    }

    async fn fetch_single_node_health(&self, node_name: &str, url: &str) -> NodeHealth {
        self.fetch_single_node_health_with_timeout(node_name, url, HEALTH_RPC_TIMEOUT)
            .await
    }

    async fn fetch_single_node_health_with_timeout(
        &self,
        node_name: &str,
        url: &str,
        budget: Duration,
    ) -> NodeHealth {
        let mut list_channels_result: Option<Result<Vec<ChannelBalance>, DomainError>> = None;
        let deadline = Instant::now() + budget;

        let outer = tokio::time::timeout(budget, async {
            let res: Result<ListChannelsResponse, DomainError> = self
                .call_rpc(
                    node_name,
                    url,
                    "list_channels",
                    vec![serde_json::json!({})],
                    budget,
                )
                .await;

            let mapped = res.map(|resp| {
                resp.channels
                    .into_iter()
                    .filter(|ch| is_ready_udt_channel(ch, &self.udt_type_script))
                    .filter_map(|ch| ch.into_channel_balance())
                    .collect::<Vec<_>>()
            });
            let is_ok = mapped.is_ok();
            list_channels_result = Some(mapped);

            if is_ok {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !remaining.is_zero()
                    && let Err(err) = self
                        .call_rpc::<Value, Value>(
                            node_name,
                            url,
                            "node_info",
                            Vec::new(),
                            remaining,
                        )
                        .await
                {
                    let detail = redact_sensitive_text(&err.to_string());
                    tracing::debug!(
                        node = node_name,
                        error = %detail,
                        "best-effort fnn node_info probe failed; preserving healthy list_channels"
                    );
                }
            }
        })
        .await;

        match (outer, list_channels_result) {
            (_, Some(Ok(channels))) => NodeHealth {
                name: node_name.to_string(),
                online: true,
                channels,
            },
            (_, Some(Err(err))) => {
                let detail = redact_sensitive_text(&err.to_string());
                tracing::warn!(node = node_name, error = %detail, "fnn node_health check failed");
                NodeHealth {
                    name: node_name.to_string(),
                    online: false,
                    channels: Vec::new(),
                }
            }
            (Err(_), None) => {
                tracing::warn!(
                    node = node_name,
                    timeout_ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
                    "fnn node_health check timed out"
                );
                NodeHealth {
                    name: node_name.to_string(),
                    online: false,
                    channels: Vec::new(),
                }
            }
            (Ok(()), None) => NodeHealth {
                name: node_name.to_string(),
                online: false,
                channels: Vec::new(),
            },
        }
    }

    async fn resolve_lsp_pubkey(&self) -> Option<String> {
        if let Some(cached) = self.lsp_pubkey_cache.get() {
            return Some(cached.clone());
        }
        match self
            .call_rpc::<Value, Value>(
                "fnn-lsp",
                &self.lsp_rpc_url,
                "node_info",
                Vec::new(),
                HEALTH_RPC_TIMEOUT,
            )
            .await
        {
            Ok(val) => {
                let raw = val
                    .get("pubkey")
                    .or_else(|| val.get("node_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(pk) = raw {
                    let owned = pk.to_string();
                    let _ = self.lsp_pubkey_cache.set(owned.clone());
                    Some(owned)
                } else {
                    tracing::debug!(
                        "fnn-lsp node_info omitted pubkey/node_id; omitting trampoline_hops"
                    );
                    None
                }
            }
            Err(err) => {
                let detail = redact_sensitive_text(&err.to_string());
                tracing::debug!(
                    error = %detail,
                    "best-effort fnn-lsp node_info lookup failed; omitting trampoline_hops"
                );
                None
            }
        }
    }

    async fn cancel_and_reconcile_rebalance_payment(&self, payment_hash: &str) -> bool {
        let _ = self
            .cancel_invoice_on_node_with_timeout(
                "fnn-buyer",
                &self.buyer_rpc_url,
                payment_hash,
                HEALTH_RPC_TIMEOUT,
            )
            .await;
        if let Ok(final_resp) = self
            .call_rpc::<_, Value>(
                "fnn-seller",
                &self.seller_rpc_url,
                "get_payment",
                vec![PaymentHashRequest { payment_hash }],
                HEALTH_RPC_TIMEOUT,
            )
            .await
            && let Ok(final_parsed) = parse_payment_result(&final_resp)
            && final_parsed.status == FiberPaymentStatus::Success
        {
            return true;
        }
        false
    }

    async fn execute_reverse_rebalance_leg(
        &self,
        amount_udt_base: u64,
        trampoline_hops: Option<&[String]>,
    ) -> Result<(), DomainError> {
        let preimage = generate_random_bytes::<32>()?;
        let payment_hash = format!("0x{}", sha256_hex(&*preimage));
        let payment_preimage = Zeroizing::new(format!("0x{}", hex::encode(*preimage)));

        let inv_req = NewRegularInvoiceRequest {
            amount: to_hex_u64(amount_udt_base),
            currency: &self.network_currency,
            description: "KagiDrop circular reverse rebalance",
            payment_preimage: payment_preimage.as_str(),
            hash_algorithm: "sha256",
            expiry: to_hex_u64(REBALANCE_INVOICE_EXPIRY_SECS),
            final_expiry_delta: to_hex_u64(DEFAULT_FINAL_EXPIRY_DELTA_MS),
            allow_mpp: true,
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
            trampoline_hops,
        };

        let mut last_resp: Value = match self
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

        let mut parsed = match parse_payment_result(&last_resp) {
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
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if self
                    .cancel_and_reconcile_rebalance_payment(&payment_hash)
                    .await
                {
                    return Ok(());
                }
                return Err(DomainError::UpstreamRpc(
                    "[fnn-seller] circular reverse rebalance timed out while payment still inflight"
                        .to_string(),
                ));
            }
            tokio::time::sleep(REBALANCE_POLL_INTERVAL.min(remaining)).await;
            let poll_budget = deadline.saturating_duration_since(Instant::now());
            if poll_budget.is_zero() {
                continue;
            }
            last_resp = match self
                .call_rpc(
                    "fnn-seller",
                    &self.seller_rpc_url,
                    "get_payment",
                    vec![PaymentHashRequest {
                        payment_hash: &payment_hash,
                    }],
                    poll_budget,
                )
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    if self
                        .cancel_and_reconcile_rebalance_payment(&payment_hash)
                        .await
                    {
                        return Ok(());
                    }
                    return Err(err);
                }
            };
            parsed = match parse_payment_result(&last_resp) {
                Ok(p) => p,
                Err(err) => {
                    let _ = self
                        .cancel_invoice_on_node_with_timeout(
                            "fnn-buyer",
                            &self.buyer_rpc_url,
                            &payment_hash,
                            HEALTH_RPC_TIMEOUT,
                        )
                        .await;
                    return Err(err);
                }
            };
        }

        if parsed.status == FiberPaymentStatus::Failed {
            let _ = self
                .cancel_invoice_on_node("fnn-buyer", &self.buyer_rpc_url, &payment_hash)
                .await;
            let reason = last_resp
                .get("failed_error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_sensitive_text);
            return Err(DomainError::UpstreamRpc(match reason {
                Some(detail) => {
                    format!("[fnn-seller] circular reverse rebalance payment failed: {detail}")
                }
                None => "[fnn-seller] circular reverse rebalance payment failed".to_string(),
            }));
        }

        Ok(())
    }
}

fn is_splittable_rebalance_route_error(err: &DomainError) -> bool {
    let DomainError::UpstreamRpc(msg) = err else {
        return false;
    };
    const SPLITTABLE_MARKERS: [&str; 6] = [
        "PathFind error",
        "Failed to build route",
        "Insufficient balance",
        "TlcAmountExceedLimit",
        "TemporaryChannelFailure",
        "TrampolineFailed",
    ];
    SPLITTABLE_MARKERS
        .iter()
        .any(|marker| msg.contains(marker))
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

        let trampoline_hops = self.resolve_lsp_pubkey().await.map(|pk| vec![pk]);
        let max_fee_amount_hex = to_hex_u64(max_fee_amount);
        let max_fee_rate_hex = to_hex_u64(max_fee_rate);
        let req = SendPaymentRequest {
            invoice,
            max_fee_amount: &max_fee_amount_hex,
            max_fee_rate: &max_fee_rate_hex,
            trampoline_hops: trampoline_hops.as_deref(),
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

        let trampoline_hops = self.resolve_lsp_pubkey().await.map(|pk| vec![pk]);
        match self
            .execute_reverse_rebalance_leg(amount_udt_base, trampoline_hops.as_deref())
            .await
        {
            Ok(()) => return Ok(()),
            Err(err)
                if trampoline_hops.is_none()
                    || !is_splittable_rebalance_route_error(&err)
                    || amount_udt_base < 2 * MIN_REBALANCE_TRANCHE_UDT_BASE =>
            {
                return Err(err);
            }
            Err(err) => {
                let detail = redact_sensitive_text(&err.to_string());
                tracing::debug!(
                    amount_udt_base,
                    error = %detail,
                    "single-shot trampoline reverse rebalance exceeded single-channel liquidity; splitting into tranches"
                );
            }
        }

        let mut remaining = amount_udt_base;
        let mut max_chunk = (amount_udt_base / 2).max(MIN_REBALANCE_TRANCHE_UDT_BASE);
        let mut attempts = 0usize;

        while remaining > 0 {
            if attempts >= MAX_REBALANCE_TRANCHE_ATTEMPTS {
                return Err(DomainError::UpstreamRpc(format!(
                    "[fnn-seller] circular reverse rebalance exceeded {MAX_REBALANCE_TRANCHE_ATTEMPTS} tranche attempts with {remaining} base UDT remaining"
                )));
            }
            attempts += 1;
            let tranche = remaining.min(max_chunk);
            match self
                .execute_reverse_rebalance_leg(tranche, trampoline_hops.as_deref())
                .await
            {
                Ok(()) => {
                    remaining -= tranche;
                }
                Err(err)
                    if is_splittable_rebalance_route_error(&err)
                        && tranche >= 2 * MIN_REBALANCE_TRANCHE_UDT_BASE =>
                {
                    max_chunk = (tranche / 2).max(MIN_REBALANCE_TRANCHE_UDT_BASE);
                }
                Err(err) => return Err(err),
            }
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
    payment_preimage: &'a str,
    hash_algorithm: &'a str,
    expiry: String,
    final_expiry_delta: String,
    allow_mpp: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    trampoline_hops: Option<&'a [String]>,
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
        let Some(local_balance_base) = self.local_balance.as_ref().and_then(parse_value_u64) else {
            tracing::warn!(
                channel_id = %channel_id,
                "omitting ready UDT channel because local_balance is missing or exceeds u64::MAX"
            );
            return None;
        };
        let Some(remote_balance_base) = self.remote_balance.as_ref().and_then(parse_value_u64) else {
            tracing::warn!(
                channel_id = %channel_id,
                "omitting ready UDT channel because remote_balance is missing or exceeds u64::MAX"
            );
            return None;
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, response::IntoResponse, routing::post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockHealthNodeConfig {
        list_channels_delay: Duration,
        node_info_mode: NodeInfoTestMode,
        node_info_calls: Arc<AtomicUsize>,
        udt: UdtTypeScript,
    }

    #[derive(Clone, Copy)]
    enum NodeInfoTestMode {
        Ok,
        Unsupported,
        MalformedJson,
        Hang,
    }

    async fn spawn_mock_health_server(cfg: MockHealthNodeConfig) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/",
                post(
                    |State(cfg): State<MockHealthNodeConfig>, axum::Json(req): axum::Json<Value>| async move {
                        let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        match method {
                            "list_channels" => {
                                if !cfg.list_channels_delay.is_zero() {
                                    tokio::time::sleep(cfg.list_channels_delay).await;
                                }
                                axum::Json(serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "channels": [
                                            {
                                                "channel_id": "0xaa",
                                                "state": "ChannelReady",
                                                "local_balance": "0x64",
                                                "remote_balance": "0xc8",
                                                "pending_tlcs": [],
                                                "funding_udt_type_script": {
                                                    "code_hash": cfg.udt.code_hash,
                                                    "hash_type": cfg.udt.hash_type,
                                                    "args": cfg.udt.args
                                                }
                                            },
                                            {
                                                "channel_id": "0xbb",
                                                "state": "ShuttingDown",
                                                "local_balance": "0x64",
                                                "remote_balance": "0x64",
                                                "funding_udt_type_script": {
                                                    "code_hash": cfg.udt.code_hash,
                                                    "hash_type": cfg.udt.hash_type,
                                                    "args": cfg.udt.args
                                                }
                                            },
                                            {
                                                "channel_id": "0xcc",
                                                "state": "CHANNEL_READY",
                                                "local_balance": "0x10",
                                                "remote_balance": "0x20"
                                            }
                                        ]
                                    }
                                }))
                                .into_response()
                            }
                            "node_info" => {
                                cfg.node_info_calls.fetch_add(1, AtomicOrdering::SeqCst);
                                match cfg.node_info_mode {
                                    NodeInfoTestMode::Ok => axum::Json(serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "version": "0.11.0-rc1" }
                                    }))
                                    .into_response(),
                                    NodeInfoTestMode::Unsupported => axum::Json(serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32601, "message": "method not found" }
                                    }))
                                    .into_response(),
                                    NodeInfoTestMode::MalformedJson => {
                                        (axum::http::StatusCode::OK, "{not-valid-json").into_response()
                                    }
                                    NodeInfoTestMode::Hang => {
                                        tokio::time::sleep(Duration::from_secs(5)).await;
                                        axum::Json(serde_json::json!({
                                            "jsonrpc": "2.0",
                                            "id": id,
                                            "result": {}
                                        }))
                                        .into_response()
                                    }
                                }
                            }
                            _ => axum::Json(serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "unsupported" }
                            }))
                            .into_response(),
                        }
                    },
                ),
            )
            .with_state(cfg);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn test_udt() -> UdtTypeScript {
        UdtTypeScript {
            code_hash: format!("0x{}", "11".repeat(32)),
            hash_type: "type".to_string(),
            args: "0xabcd".to_string(),
        }
    }

    #[tokio::test]
    async fn node_health_enforces_2s_cap_and_preserves_channels_when_node_info_fails_or_hangs() {
        let udt = test_udt();
        let buyer_info_calls = Arc::new(AtomicUsize::new(0));
        let lsp_info_calls = Arc::new(AtomicUsize::new(0));
        let seller_info_calls = Arc::new(AtomicUsize::new(0));

        // Buyer: list_channels succeeds, node_info returns -32601 -> still online + called node_info
        let buyer_url = spawn_mock_health_server(MockHealthNodeConfig {
            list_channels_delay: Duration::ZERO,
            node_info_mode: NodeInfoTestMode::Unsupported,
            node_info_calls: Arc::clone(&buyer_info_calls),
            udt: udt.clone(),
        })
        .await;

        // KagiDrop_LSP: list_channels succeeds fast, node_info hangs 5s -> outer 2s cap returns online: true
        let lsp_url = spawn_mock_health_server(MockHealthNodeConfig {
            list_channels_delay: Duration::from_millis(50),
            node_info_mode: NodeInfoTestMode::Hang,
            node_info_calls: Arc::clone(&lsp_info_calls),
            udt: udt.clone(),
        })
        .await;

        // Seller: list_channels hangs 5s -> outer 2s cap marks offline with empty channels
        let seller_url = spawn_mock_health_server(MockHealthNodeConfig {
            list_channels_delay: Duration::from_secs(5),
            node_info_mode: NodeInfoTestMode::Ok,
            node_info_calls: Arc::clone(&seller_info_calls),
            udt: udt.clone(),
        })
        .await;

        let client = FnnRpcClient::new(buyer_url, lsp_url, seller_url, "Fibt", udt).unwrap();
        let start = Instant::now();
        let nodes = client.node_health().await;
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(2_400),
            "concurrent 3-node health check exceeded 2.4s cap: {elapsed:?}"
        );
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].name, "Buyer");
        assert!(nodes[0].online);
        assert_eq!(nodes[0].channels.len(), 1);
        assert_eq!(nodes[0].channels[0].channel_id, "0xaa");
        assert_eq!(nodes[0].channels[0].local_balance_base, 100);
        assert_eq!(nodes[0].channels[0].remote_balance_base, 200);
        assert_eq!(nodes[0].channels[0].capacity_base, 300);
        assert_eq!(buyer_info_calls.load(AtomicOrdering::SeqCst), 1);

        assert_eq!(nodes[1].name, "KagiDrop_LSP");
        assert!(nodes[1].online);
        assert_eq!(nodes[1].channels.len(), 1);
        assert_eq!(lsp_info_calls.load(AtomicOrdering::SeqCst), 1);

        assert_eq!(nodes[2].name, "Seller");
        assert!(!nodes[2].online);
        assert!(nodes[2].channels.is_empty());
        assert_eq!(seller_info_calls.load(AtomicOrdering::SeqCst), 0);
    }

    #[tokio::test]
    async fn node_health_tolerates_malformed_node_info_json() {
        let udt = test_udt();
        let calls = Arc::new(AtomicUsize::new(0));
        let url = spawn_mock_health_server(MockHealthNodeConfig {
            list_channels_delay: Duration::ZERO,
            node_info_mode: NodeInfoTestMode::MalformedJson,
            node_info_calls: Arc::clone(&calls),
            udt: udt.clone(),
        })
        .await;

        let client = FnnRpcClient::new(url.clone(), url.clone(), url, "Fibt", udt).unwrap();
        let health = client.fetch_single_node_health("Buyer", &client.buyer_rpc_url).await;
        assert!(health.online);
        assert_eq!(health.channels.len(), 1);
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
    }

    #[tokio::test]
    async fn node_health_handles_slow_list_channels_with_hanging_node_info_and_rejects_userinfo_urls() {
        let udt = test_udt();
        let userinfo_err = FnnRpcClient::new(
            "http://rpcuser:rpcpass@127.0.0.1:8227",
            "http://127.0.0.1:8228",
            "http://127.0.0.1:8229",
            "Fibt",
            udt.clone(),
        )
        .unwrap_err();
        assert!(matches!(userinfo_err, DomainError::Internal(_)));

        let calls = Arc::new(AtomicUsize::new(0));
        let slow_url = spawn_mock_health_server(MockHealthNodeConfig {
            list_channels_delay: Duration::from_millis(1_100),
            node_info_mode: NodeInfoTestMode::Hang,
            node_info_calls: Arc::clone(&calls),
            udt: udt.clone(),
        })
        .await;

        let listener_err = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_addr = listener_err.local_addr().unwrap();
        let err_app = axum::Router::new().route(
            "/",
            axum::routing::post(|| async {
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "upstream failure seller_token=hidden999",
                )
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener_err, err_app).await;
        });
        let err_url = format!("http://{err_addr}");

        let client = FnnRpcClient::new(slow_url.clone(), err_url, slow_url, "Fibt", udt).unwrap();
        let started = Instant::now();
        let nodes = client.node_health().await;
        let elapsed = started.elapsed();

        assert!(elapsed < Duration::from_millis(2_400), "exceeded 2.4s: {elapsed:?}");
        assert!(nodes[0].online);
        assert_eq!(nodes[0].channels.len(), 1);
        assert!(!nodes[1].online);
        assert!(nodes[1].channels.is_empty());
        assert!(nodes[2].online);
        assert!(calls.load(AtomicOrdering::SeqCst) >= 1);
    }

    #[tokio::test]
    async fn call_rpc_enforces_url_scheme_query_cap_2mib_response_and_utf8_4kib_error_truncation() {
        let udt = test_udt();

        for bad_url in [
            "ws://127.0.0.1:8227",
            "file:///tmp/fiber.sock",
            "http://127.0.0.1:8227/?token=abc",
            "http://127.0.0.1:8227/#frag",
        ] {
            let err = FnnRpcClient::new(
                bad_url,
                "http://127.0.0.1:8228",
                "http://127.0.0.1:8229",
                "Fibt",
                udt.clone(),
            )
            .unwrap_err();
            assert!(
                matches!(err, DomainError::Internal(_)),
                "expected rejection for URL '{bad_url}', got {err:?}"
            );
        }

        // 1) Over-2 MiB JSON-RPC body must fail closed with byte cap error
        let huge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let huge_addr = huge_listener.local_addr().unwrap();
        let huge_app = Router::new().route(
            "/",
            post(|| async {
                let padding = "a".repeat(MAX_RPC_RESPONSE_BYTES + 128);
                (
                    axum::http::StatusCode::OK,
                    format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{padding}"}}"#),
                )
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(huge_listener, huge_app).await;
        });

        let huge_client = FnnRpcClient::new(
            format!("http://{huge_addr}"),
            format!("http://{huge_addr}"),
            format!("http://{huge_addr}"),
            "Fibt",
            udt.clone(),
        )
        .unwrap();
        let huge_err = huge_client.buyer_get_payment(&"11".repeat(32)).await.unwrap_err();
        let huge_msg = huge_err.to_string();
        assert!(
            huge_msg.contains("byte cap"),
            "expected > 2 MiB byte cap error, got: {huge_msg}"
        );

        // 2) > 4 KiB multi-byte UTF-8 JSON-RPC error object truncates on valid char boundary
        let utf8_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let utf8_addr = utf8_listener.local_addr().unwrap();
        let utf8_app = Router::new().route(
            "/",
            post(|axum::Json(req): axum::Json<Value>| async move {
                let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                let multibyte_msg = "é🦀".repeat(1_200);
                axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": multibyte_msg }
                }))
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(utf8_listener, utf8_app).await;
        });

        let utf8_client = FnnRpcClient::new(
            format!("http://{utf8_addr}"),
            format!("http://{utf8_addr}"),
            format!("http://{utf8_addr}"),
            "Fibt",
            udt,
        )
        .unwrap();
        let utf8_err = utf8_client.buyer_get_payment(&"22".repeat(32)).await.unwrap_err();
        let utf8_msg = utf8_err.to_string();
        assert!(
            utf8_msg.ends_with("...[truncated]"),
            "expected truncated error suffix, got tail: {:?}",
            &utf8_msg[utf8_msg.len().saturating_sub(40)..]
        );
        let detail_part = utf8_msg
            .rsplit_once("error: ")
            .map(|(_, tail)| tail)
            .unwrap()
            .strip_suffix("...[truncated]")
            .unwrap();
        assert!(detail_part.len() <= MAX_RPC_ERROR_BODY_BYTES);
    }

    #[tokio::test]
    async fn trampoline_hops_resolved_cached_and_hold_invoice_omits_allow_mpp() {
        let udt = test_udt();
        let lsp_info_calls = Arc::new(AtomicUsize::new(0));
        let captured_buyer_pays = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let captured_hold_reqs = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));

        let lsp_pk = "030fd8bf0df12f66723b8735029caba666ebae58f4185631ae69b277d3a6dad31a";

        // 1. Mock LSP returning pubkey on node_info
        let lsp_calls_clone = Arc::clone(&lsp_info_calls);
        let lsp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lsp_addr = lsp_listener.local_addr().unwrap();
        let lsp_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| {
                let lsp_calls_clone = Arc::clone(&lsp_calls_clone);
                async move {
                    let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    if method == "node_info" {
                        lsp_calls_clone.fetch_add(1, AtomicOrdering::SeqCst);
                        return axum::Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "pubkey": lsp_pk }
                        }));
                    }
                    axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "unsupported" }
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(lsp_listener, lsp_app).await;
        });

        // 2. Mock Buyer capturing send_payment params
        let pays_clone = Arc::clone(&captured_buyer_pays);
        let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let buyer_addr = buyer_listener.local_addr().unwrap();
        let buyer_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| {
                let pays_clone = Arc::clone(&pays_clone);
                async move {
                    let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let params = req.pointer("/params/0").cloned().unwrap_or(Value::Null);
                    pays_clone.lock().unwrap().push(params);
                    axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "status": "Inflight" }
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(buyer_listener, buyer_app).await;
        });

        // 3. Mock Seller capturing new_invoice params
        let hold_clone = Arc::clone(&captured_hold_reqs);
        let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seller_addr = seller_listener.local_addr().unwrap();
        let seller_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| {
                let hold_clone = Arc::clone(&hold_clone);
                async move {
                    let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let params = req.pointer("/params/0").cloned().unwrap_or(Value::Null);
                    hold_clone.lock().unwrap().push(params);
                    axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "invoice_address": "fibt1test_hold" }
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(seller_listener, seller_app).await;
        });

        let client = FnnRpcClient::new(
            format!("http://{buyer_addr}"),
            format!("http://{lsp_addr}"),
            format!("http://{seller_addr}"),
            "Fibt",
            udt.clone(),
        )
        .unwrap();

        // Repeated buyer_send_payment calls include trampoline_hops and cache LSP node_info after 1 call
        client
            .buyer_send_payment("fibt1inv1", 10_000, 16)
            .await
            .unwrap();
        client
            .buyer_send_payment("fibt1inv2", 10_000, 16)
            .await
            .unwrap();
        assert_eq!(lsp_info_calls.load(AtomicOrdering::SeqCst), 1);

        {
            let pays = captured_buyer_pays.lock().unwrap();
            assert_eq!(pays.len(), 2);
            for p in pays.iter() {
                assert_eq!(p.get("trampoline_hops"), Some(&serde_json::json!([lsp_pk])));
            }
        }

        // Hold Invoice creation omits allow_mpp and payment_preimage
        client
            .seller_new_hold_invoice(HoldInvoiceParams {
                amount_udt_base: 95_000_000_000,
                description: "test hold".to_string(),
                payment_hash_hex: format!("0x{}", "ab".repeat(32)),
                expiry_secs: 86_400,
                final_expiry_delta_ms: DEFAULT_FINAL_EXPIRY_DELTA_MS,
                udt_type_script: udt.clone(),
            })
            .await
            .unwrap();
        {
            let holds = captured_hold_reqs.lock().unwrap();
            assert_eq!(holds.len(), 1);
            assert!(holds[0].get("allow_mpp").is_none());
            assert!(holds[0].get("payment_preimage").is_none());
        }

        // When LSP returns -32601 on node_info, send_payment omits trampoline_hops
        let unsupported_lsp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unsupported_addr = unsupported_lsp.local_addr().unwrap();
        let unsupported_app = Router::new().route(
            "/",
            post(|axum::Json(req): axum::Json<Value>| async move {
                let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "method not found" }
                }))
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(unsupported_lsp, unsupported_app).await;
        });

        let fallback_client = FnnRpcClient::new(
            format!("http://{buyer_addr}"),
            format!("http://{unsupported_addr}"),
            format!("http://{seller_addr}"),
            "Fibt",
            udt,
        )
        .unwrap();
        fallback_client
            .buyer_send_payment("fibt1inv3", 10_000, 16)
            .await
            .unwrap();
        let pays = captured_buyer_pays.lock().unwrap();
        assert_eq!(pays.len(), 3);
        assert!(pays[2].get("trampoline_hops").is_none());
    }

    #[tokio::test]
    async fn trampoline_rebalance_splits_into_tranches_when_single_shot_exceeds_channel_liquidity() {
        let udt = test_udt();
        let lsp_pk = "030fd8bf0df12f66723b8735029caba666ebae58f4185631ae69b277d3a6dad31a";
        let invoice_amounts = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<String, u64>::new()));
        let succeeded_amounts = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let cancelled_count = Arc::new(AtomicUsize::new(0));
        let inv_seq = Arc::new(AtomicUsize::new(0));

        // 1. Mock LSP returning pubkey
        let lsp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lsp_addr = lsp_listener.local_addr().unwrap();
        let lsp_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| async move {
                let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "node_info" {
                    return axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "pubkey": lsp_pk }
                    }));
                }
                axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "unsupported" }
                }))
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(lsp_listener, lsp_app).await;
        });

        // 2. Mock Buyer issuing regular invoices and tracking cancels
        let buyer_amounts = Arc::clone(&invoice_amounts);
        let buyer_cancels = Arc::clone(&cancelled_count);
        let buyer_seq = Arc::clone(&inv_seq);
        let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let buyer_addr = buyer_listener.local_addr().unwrap();
        let buyer_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| {
                let buyer_amounts = Arc::clone(&buyer_amounts);
                let buyer_cancels = Arc::clone(&buyer_cancels);
                let buyer_seq = Arc::clone(&buyer_seq);
                async move {
                    let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    match method {
                        "new_invoice" => {
                            let amt = req
                                .pointer("/params/0/amount")
                                .and_then(parse_value_u64)
                                .unwrap();
                            let n = buyer_seq.fetch_add(1, AtomicOrdering::SeqCst);
                            let addr = format!("fibt1rev_{n}");
                            buyer_amounts.lock().unwrap().insert(addr.clone(), amt);
                            axum::Json(serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "invoice_address": addr }
                            }))
                        }
                        "cancel_invoice" => {
                            buyer_cancels.fetch_add(1, AtomicOrdering::SeqCst);
                            axum::Json(serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            }))
                        }
                        _ => axum::Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "unsupported" }
                        })),
                    }
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(buyer_listener, buyer_app).await;
        });

        // 3. Mock Seller failing > 500_000_000 with PathFind error and succeeding <= 500_000_000
        let seller_amounts = Arc::clone(&invoice_amounts);
        let seller_paid = Arc::clone(&succeeded_amounts);
        let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seller_addr = seller_listener.local_addr().unwrap();
        let seller_app = Router::new().route(
            "/",
            post(move |axum::Json(req): axum::Json<Value>| {
                let seller_amounts = Arc::clone(&seller_amounts);
                let seller_paid = Arc::clone(&seller_paid);
                async move {
                    let id = req.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    if method == "send_payment" {
                        let inv = req
                            .pointer("/params/0/invoice")
                            .and_then(Value::as_str)
                            .unwrap();
                        let hops = req.pointer("/params/0/trampoline_hops").cloned();
                        assert_eq!(hops, Some(serde_json::json!([lsp_pk])));
                        let amt = *seller_amounts.lock().unwrap().get(inv).unwrap();
                        if amt > 500_000_000 {
                            return axum::Json(serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32000,
                                    "message": "Build payment route error: Failed to build route, PathFind error: no path found"
                                }
                            }));
                        }
                        seller_paid.lock().unwrap().push(amt);
                        return axum::Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "payment_hash": format!("0x{}", "cd".repeat(32)),
                                "status": "Success",
                                "fee": "0x1",
                                "payment_preimage": format!("0x{}", "ef".repeat(32)),
                            }
                        }));
                    }
                    axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "unsupported" }
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(seller_listener, seller_app).await;
        });

        let client = FnnRpcClient::new(
            format!("http://{buyer_addr}"),
            format!("http://{lsp_addr}"),
            format!("http://{seller_addr}"),
            "Fibt",
            udt,
        )
        .unwrap();

        client.execute_reverse_rebalance(800_000_000).await.unwrap();

        let paid = succeeded_amounts.lock().unwrap().clone();
        assert_eq!(paid, vec![400_000_000, 400_000_000]);
        assert_eq!(paid.iter().sum::<u64>(), 800_000_000);
        assert_eq!(cancelled_count.load(AtomicOrdering::SeqCst), 1);
    }
}
