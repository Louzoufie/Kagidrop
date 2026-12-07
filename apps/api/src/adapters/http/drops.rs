use std::net::SocketAddr;
use std::time::Duration;

use axum::{
    Extension, Json,
    body::{Body, to_bytes},
    extract::multipart::{Field, Multipart, MultipartError, MultipartRejection},
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use zeroize::{Zeroize, Zeroizing};

use crate::application::demo_registry::DemoDropDto;
use crate::application::drop_service::{CreateDropInput, DEFAULT_INTERACTIVE_DEMO_YIELD};
use crate::domain::attest::validate_and_clean_filename;
use crate::domain::crypto::AES_GCM_OVERHEAD_BYTES;
use crate::domain::error::DomainError;
use crate::domain::models::AttestationManifest;
use crate::domain::pricing::parse_and_calculate_pricing;

use super::AppState;
use super::error::ApiError;
use super::rate_limit::extract_client_ip;

pub(super) const MAX_ACTION_BODY_BYTES: usize = 4 * 1024;
const MAX_SELLER_TOKEN_HEADER_BYTES: usize = 256;
const MAX_PRICE_FIELD_BYTES: usize = 64;
const MULTIPART_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const OVERALL_MULTIPART_TIMEOUT: Duration = Duration::from_secs(60);
const EARLY_ERROR_DRAIN_MAX_BYTES: usize = 64 * 1024;
const EARLY_ERROR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Serialize)]
struct CreateDropResponseDto<'a> {
    drop_id: &'a str,
    hold_invoice: &'a str,
    seller_token: &'a str,
    salt_b64url: &'a str,
    expires_at: i64,
    manifest: &'a AttestationManifest,
}

#[derive(Serialize)]
struct DemoPayResponseDto {
    status: &'static str,
}

#[derive(Serialize)]
struct DemoTimeoutResponseDto {
    status: &'static str,
}

#[derive(Serialize)]
struct CancelDropResponseDto {
    status: &'static str,
}

#[derive(Serialize)]
struct DemoDropsResponseDto {
    drops: Vec<DemoDropDto>,
}

#[derive(Serialize)]
struct ReissueDropResponseDto {
    hold_invoice: String,
    expires_at: i64,
    manifest: AttestationManifest,
}

pub(super) async fn post_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop creation pipeline is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    // Enforce per-IP token bucket and 1-slot worker semaphore BEFORE reading multipart payload.
    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.drops_rate_limiter.check(client_ip).await?;
    let (_interactive_guard, permit) = drop_service
        .acquire_interactive_attestation_permit(DEFAULT_INTERACTIVE_DEMO_YIELD)
        .await?;

    let mut multipart = multipart.map_err(map_multipart_rejection)?;

    let (filename, net_udt_base, plaintext_buf) = match tokio::time::timeout(
        OVERALL_MULTIPART_TIMEOUT,
        parse_drop_multipart_fields(&mut multipart, state.config.max_upload_bytes),
    )
    .await
    {
        Ok(Ok(parsed)) => parsed,
        Ok(Err(err)) => {
            if err.status != StatusCode::PAYLOAD_TOO_LARGE {
                drain_multipart_bounded(&mut multipart).await;
            }
            return Err(err);
        }
        Err(_) => {
            return Err(ApiError::from(DomainError::InvalidInput(
                "multipart upload exceeded maximum allowed duration".to_string(),
            )));
        }
    };

    let created = drop_service
        .create_drop_with_permit(
            permit,
            CreateDropInput {
                filename,
                plaintext_buf,
                net_udt_base,
                is_demo: false,
            },
        )
        .await?;

    let dto = CreateDropResponseDto {
        drop_id: created.drop_id.as_str(),
        hold_invoice: &created.hold_invoice,
        seller_token: created.seller_token.as_str(),
        salt_b64url: created.salt_b64url.as_str(),
        expires_at: created.expires_at,
        manifest: &created.manifest,
    };

    Ok((StatusCode::CREATED, super::no_store_headers(), Json(dto)).into_response())
}

pub(super) async fn get_demo_drops(State(state): State<AppState>) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Demo drops service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let drops = drop_service.list_demo_drops().await?;
    Ok((
        StatusCode::OK,
        super::no_store_headers(),
        Json(DemoDropsResponseDto { drops }),
    )
        .into_response())
}

pub(super) async fn get_drop_metadata(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop metadata service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let metadata = drop_service.get_public_drop(&id).await?;
    Ok((StatusCode::OK, super::no_store_headers(), Json(metadata)).into_response())
}

pub(super) async fn post_demo_pay(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Body,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Demo payment service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.demo_pay_rate_limiter.check(client_ip).await?;

    parse_empty_json_object_body(body, "demo-pay").await?;

    drop_service.demo_pay(&id).await?;

    Ok((
        StatusCode::ACCEPTED,
        super::no_store_headers(),
        Json(DemoPayResponseDto { status: "Inflight" }),
    )
        .into_response())
}

pub(super) async fn post_demo_timeout(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Body,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Demo timeout simulation service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.demo_pay_rate_limiter.check(client_ip).await?;

    parse_empty_json_object_body(body, "demo-timeout").await?;

    let outcome = drop_service.demo_timeout(&id).await?;

    Ok((
        StatusCode::ACCEPTED,
        super::no_store_headers(),
        Json(DemoTimeoutResponseDto {
            status: outcome.status,
        }),
    )
        .into_response())
}

pub(super) async fn post_cancel_drop(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Body,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop lifecycle service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.lifecycle_rate_limiter.check(client_ip).await?;

    let seller_token = extract_seller_token(&headers)?;
    parse_empty_json_object_body(body, "cancel").await?;

    drop_service
        .cancel_drop(&id, seller_token.as_str())
        .await?;

    Ok((
        StatusCode::OK,
        super::no_store_headers(),
        Json(CancelDropResponseDto {
            status: "Cancelled",
        }),
    )
        .into_response())
}

pub(super) async fn post_reissue_drop(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Body,
) -> Result<Response, ApiError> {
    let Some(drop_service) = state.drop_service.as_ref() else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop lifecycle service is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.lifecycle_rate_limiter.check(client_ip).await?;

    let seller_token = extract_seller_token(&headers)?;
    parse_empty_json_object_body(body, "reissue").await?;

    let reissued = drop_service
        .reissue_drop(&id, seller_token.as_str())
        .await?;

    Ok((
        StatusCode::OK,
        super::no_store_headers(),
        Json(ReissueDropResponseDto {
            hold_invoice: reissued.hold_invoice,
            expires_at: reissued.expires_at,
            manifest: reissued.manifest,
        }),
    )
        .into_response())
}

fn extract_seller_token(headers: &HeaderMap) -> Result<Zeroizing<String>, ApiError> {
    let mut values = headers.get_all("x-seller-token").iter();
    let Some(first) = values.next() else {
        return Err(ApiError::from(DomainError::Unauthorized(
            "missing X-Seller-Token header".to_string(),
        )));
    };
    if values.next().is_some() {
        return Err(ApiError::from(DomainError::Unauthorized(
            "duplicate X-Seller-Token header".to_string(),
        )));
    }
    let raw = first.to_str().map_err(|_| {
        ApiError::from(DomainError::Unauthorized(
            "malformed X-Seller-Token header".to_string(),
        ))
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SELLER_TOKEN_HEADER_BYTES
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ApiError::from(DomainError::Unauthorized(
            "missing or malformed X-Seller-Token header".to_string(),
        )));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

pub(super) async fn parse_empty_json_object_body(
    body: Body,
    endpoint_label: &str,
) -> Result<(), ApiError> {
    let body = to_bytes(body, MAX_ACTION_BODY_BYTES).await.map_err(|_| {
        ApiError::from(DomainError::PayloadTooLarge(format!(
            "{endpoint_label} request body exceeds 4 KiB ceiling"
        )))
    })?;

    if !body.iter().all(u8::is_ascii_whitespace) {
        let parsed: serde_json::Value = serde_json::from_slice(&body).map_err(|err| {
            ApiError::from(DomainError::InvalidInput(format!(
                "invalid JSON body for {endpoint_label}: {err}"
            )))
        })?;
        let Some(obj) = parsed.as_object() else {
            return Err(ApiError::from(DomainError::InvalidInput(format!(
                "{endpoint_label} request body must be a JSON object"
            ))));
        };
        if !obj.is_empty() {
            return Err(ApiError::from(DomainError::InvalidInput(format!(
                "{endpoint_label} request body must be an empty JSON object {{}}"
            ))));
        }
    }

    Ok(())
}

async fn parse_drop_multipart_fields(
    multipart: &mut Multipart,
    max_upload_bytes: u64,
) -> Result<(String, u64, Zeroizing<Vec<u8>>), ApiError> {
    let mut net_udt_base: Option<u64> = None;
    let mut file_buf: Option<Zeroizing<Vec<u8>>> = None;
    let mut filename: Option<String> = None;

    while let Some(mut field) = next_field_with_timeout(multipart).await? {
        let Some(field_name) = field.name().map(str::to_owned) else {
            return Err(ApiError::from(DomainError::InvalidInput(
                "multipart field missing name attribute".to_string(),
            )));
        };

        match field_name.as_str() {
            "net_udt_base" => {
                if net_udt_base.is_some() {
                    return Err(ApiError::from(DomainError::InvalidInput(
                        "duplicate 'net_udt_base' field".to_string(),
                    )));
                }
                let raw = read_bounded_text_field(&mut field, MAX_PRICE_FIELD_BYTES).await?;
                let pricing = parse_and_calculate_pricing(raw.trim())?;
                net_udt_base = Some(pricing.net_udt_base);
            }
            "file" => {
                if file_buf.is_some() {
                    return Err(ApiError::from(DomainError::InvalidInput(
                        "duplicate 'file' field".to_string(),
                    )));
                }
                let provided_name = field
                    .file_name()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("deliverable");
                let clean_name = validate_and_clean_filename(provided_name)?;
                let mut stream_buf = Zeroizing::new(Vec::new());
                while let Some(chunk) = next_chunk_with_timeout(&mut field).await? {
                    append_zeroizing_chunk(&mut stream_buf, &chunk, max_upload_bytes)?;
                }
                filename = Some(clean_name);
                file_buf = Some(stream_buf);
            }
            other => {
                return Err(ApiError::from(DomainError::InvalidInput(format!(
                    "unexpected multipart field '{other}'"
                ))));
            }
        }
    }

    let net_udt_base = net_udt_base.ok_or_else(|| {
        ApiError::from(DomainError::InvalidPrice(
            "missing required 'net_udt_base' field".to_string(),
        ))
    })?;
    let plaintext_buf = file_buf.ok_or_else(|| {
        ApiError::from(DomainError::InvalidInput(
            "missing required 'file' field".to_string(),
        ))
    })?;
    let filename = filename.unwrap_or_else(|| "deliverable".to_string());

    Ok((filename, net_udt_base, plaintext_buf))
}

/// Drains up to `EARLY_ERROR_DRAIN_MAX_BYTES` within `EARLY_ERROR_DRAIN_TIMEOUT` on early non-413
/// validation failures so HTTP/1.1 streaming clients (`fetch`/`undici`) cleanly read the JSON error
/// instead of hitting a socket write reset (`ECONNABORTED`).
async fn drain_multipart_bounded(multipart: &mut Multipart) {
    let _ = tokio::time::timeout(EARLY_ERROR_DRAIN_TIMEOUT, async {
        let mut drained = 0usize;
        while drained < EARLY_ERROR_DRAIN_MAX_BYTES {
            match multipart.next_field().await {
                Ok(Some(mut field)) => {
                    while drained < EARLY_ERROR_DRAIN_MAX_BYTES {
                        match field.chunk().await {
                            Ok(Some(chunk)) => {
                                drained = drained.saturating_add(chunk.len());
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    })
    .await;
}

async fn next_field_with_timeout<'a>(
    multipart: &'a mut Multipart,
) -> Result<Option<Field<'a>>, ApiError> {
    tokio::time::timeout(MULTIPART_CHUNK_TIMEOUT, multipart.next_field())
        .await
        .map_err(|_| {
            ApiError::from(DomainError::InvalidInput(
                "multipart upload stalled waiting for next field".to_string(),
            ))
        })?
        .map_err(map_multipart_error)
}

async fn next_chunk_with_timeout(
    field: &mut Field<'_>,
) -> Result<Option<axum::body::Bytes>, ApiError> {
    tokio::time::timeout(MULTIPART_CHUNK_TIMEOUT, field.chunk())
        .await
        .map_err(|_| {
            ApiError::from(DomainError::InvalidInput(
                "multipart upload stalled waiting for body chunk".to_string(),
            ))
        })?
        .map_err(map_multipart_error)
}

async fn read_bounded_text_field(
    field: &mut Field<'_>,
    max_bytes: usize,
) -> Result<String, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = next_chunk_with_timeout(field).await? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ApiError::from(DomainError::InvalidInput(format!(
                "form field exceeds {max_bytes}-byte limit"
            ))));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| {
        ApiError::from(DomainError::InvalidInput(
            "form field must be valid UTF-8".to_string(),
        ))
    })
}

/// Appends `chunk` into `buf`, enforcing `max_upload_bytes` BEFORE allocating excess capacity,
/// reserving `AES_GCM_OVERHEAD_BYTES` headroom so `encrypt_in_place_with_nonce` performs zero
/// ~250 MiB reallocation/copy, and zeroizing any prior buffer allocation on relocation.
fn append_zeroizing_chunk(
    buf: &mut Zeroizing<Vec<u8>>,
    chunk: &[u8],
    max_upload_bytes: u64,
) -> Result<(), DomainError> {
    let new_len_u64 = (buf.len() as u64)
        .checked_add(chunk.len() as u64)
        .ok_or_else(|| DomainError::PayloadTooLarge("uploaded file length overflowed".to_string()))?;
    if new_len_u64 > max_upload_bytes {
        return Err(DomainError::PayloadTooLarge(format!(
            "uploaded file exceeds active MAX_UPLOAD_BYTES ({max_upload_bytes} bytes)"
        )));
    }

    let new_len = usize::try_from(new_len_u64).map_err(|_| {
        DomainError::PayloadTooLarge("uploaded file exceeds addressable RAM".to_string())
    })?;
    let needed_for_encrypt = new_len.saturating_add(AES_GCM_OVERHEAD_BYTES);
    let max_cap = usize::try_from(max_upload_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(AES_GCM_OVERHEAD_BYTES);

    if buf.capacity() < needed_for_encrypt {
        let target_cap = buf
            .capacity()
            .saturating_mul(2)
            .max(needed_for_encrypt)
            .min(max_cap);
        let mut raw_vec = Vec::new();
        raw_vec.try_reserve_exact(target_cap).map_err(|err| {
            DomainError::Internal(format!(
                "insufficient memory for upload buffer ({target_cap} bytes): {err}"
            ))
        })?;
        let mut grown = Zeroizing::new(raw_vec);
        grown.extend_from_slice(&*buf);
        buf.zeroize();
        *buf = grown;
    }

    buf.extend_from_slice(chunk);
    Ok(())
}

fn map_multipart_rejection(rej: MultipartRejection) -> ApiError {
    if rej.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::from(DomainError::PayloadTooLarge(
            "request body exceeds 265 MiB upload ceiling".to_string(),
        ))
    } else {
        ApiError::from(DomainError::InvalidInput(format!(
            "invalid multipart/form-data request: {}",
            rej.body_text()
        )))
    }
}

fn map_multipart_error(err: MultipartError) -> ApiError {
    if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::from(DomainError::PayloadTooLarge(
            "multipart payload exceeds active upload ceiling".to_string(),
        ))
    } else {
        ApiError::from(DomainError::InvalidInput(format!(
            "malformed multipart stream: {}",
            err.body_text()
        )))
    }
}
