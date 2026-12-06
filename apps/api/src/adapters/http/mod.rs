//! Axum HTTP router and canonical routes (`AD-1`, `AD-10`, `AD-12`).

pub mod error;
pub mod rate_limit;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::multipart::{Field, Multipart, MultipartError, MultipartRejection},
    extract::{ConnectInfo, DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::time::MissedTickBehavior;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::ReaderStream;
use tower_http::trace::TraceLayer;
use zeroize::{Zeroize, Zeroizing};

use crate::adapters::blob_keys::validate_preview_content_type;
use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use crate::application::drop_service::{CreateDropInput, DropService};
use crate::application::state_coordinator::{
    DropStateCoordinator, DropStatusEvent, is_ttl_expired,
};
use crate::domain::attest::validate_and_clean_filename;
use crate::domain::crypto::AES_GCM_OVERHEAD_BYTES;
use crate::domain::error::DomainError;
use crate::domain::models::{AttestationManifest, DropId, DropStatus, StorageBackend};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use crate::domain::pricing::parse_and_calculate_pricing;
use error::ApiError;
use rate_limit::{IpRateLimiter, extract_client_ip};

const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// 265 MiB multipart framing ceiling matching Caddy's `max_size` (`AD-4`, `NFR-7`).
pub const MAX_MULTIPART_BODY_BYTES: usize = 265 * 1024 * 1024;
const MAX_DEMO_PAY_BODY_BYTES: usize = 4 * 1024;
const MAX_PRICE_FIELD_BYTES: usize = 64;
const MULTIPART_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const OVERALL_MULTIPART_TIMEOUT: Duration = Duration::from_secs(60);
const EARLY_ERROR_DRAIN_MAX_BYTES: usize = 64 * 1024;
const EARLY_ERROR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const SSE_CLIENT_SEND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub blob_store: Option<Arc<dyn BlobStore>>,
    pub drop_repo: Option<Arc<dyn DropRepository>>,
    pub drop_service: Option<Arc<DropService>>,
    pub state_coordinator: Option<Arc<DropStateCoordinator>>,
    pub drops_rate_limiter: Arc<IpRateLimiter>,
    pub demo_pay_rate_limiter: Arc<IpRateLimiter>,
}

#[derive(Clone, Copy)]
enum LocalBlobKind {
    Preview,
    Ciphertext,
}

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

fn build_rate_limiters(config: &AppConfig) -> (Arc<IpRateLimiter>, Arc<IpRateLimiter>) {
    (
        Arc::new(IpRateLimiter::new(
            config.rate_limit_drops_per_min,
            config.rate_limit_drops_burst,
        )),
        Arc::new(IpRateLimiter::new(
            config.rate_limit_demo_pay_per_min,
            config.rate_limit_demo_pay_burst,
        )),
    )
}

/// Builds the Axum router with `GET /api/config`, scrubbed HTTP tracing, and canonical JSON fallbacks.
pub fn build_router(config: Arc<AppConfig>) -> Router {
    let (drops_rate_limiter, demo_pay_rate_limiter) = build_rate_limiters(&config);
    build_router_with_state(AppState {
        config,
        blob_store: None,
        drop_repo: None,
        drop_service: None,
        state_coordinator: None,
        drops_rate_limiter,
        demo_pay_rate_limiter,
    })
}

/// Builds the Axum router wired with `BlobStore` and `DropRepository` for Emergency Cut #1 streaming.
pub fn build_router_with_storage(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
) -> Router {
    let (drops_rate_limiter, demo_pay_rate_limiter) = build_rate_limiters(&config);
    build_router_with_state(AppState {
        config,
        blob_store: Some(blob_store),
        drop_repo: Some(drop_repo),
        drop_service: None,
        state_coordinator: None,
        drops_rate_limiter,
        demo_pay_rate_limiter,
    })
}

/// Builds the full Story 2.3 router wired with `BlobStore`, `DropRepository`, `FiberGateway`, and `PreimageVault`.
pub fn build_router_with_services(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    fiber_gateway: Arc<dyn FiberGateway>,
    preimage_vault: Arc<dyn PreimageVault>,
) -> Router {
    let drop_service = Arc::new(DropService::new(
        Arc::clone(&config),
        Arc::clone(&blob_store),
        Arc::clone(&drop_repo),
        fiber_gateway,
        preimage_vault,
    ));
    build_router_with_drop_service(config, blob_store, drop_repo, drop_service)
}

/// Builds the router using an externally constructed `DropService` (sharing its `DropStateCoordinator`).
pub fn build_router_with_drop_service(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    drop_service: Arc<DropService>,
) -> Router {
    let (drops_rate_limiter, demo_pay_rate_limiter) = build_rate_limiters(&config);
    let state_coordinator = Arc::clone(drop_service.state_coordinator());
    build_router_with_state(AppState {
        config,
        blob_store: Some(blob_store),
        drop_repo: Some(drop_repo),
        drop_service: Some(drop_service),
        state_coordinator: Some(state_coordinator),
        drops_rate_limiter,
        demo_pay_rate_limiter,
    })
}

/// Builds the router wired with `BlobStore`, `DropRepository`, and an explicit `DropStateCoordinator`
/// (useful for SSE-focused integration tests without `FiberGateway`).
pub fn build_router_with_coordinator(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    state_coordinator: Arc<DropStateCoordinator>,
) -> Router {
    let (drops_rate_limiter, demo_pay_rate_limiter) = build_rate_limiters(&config);
    build_router_with_state(AppState {
        config,
        blob_store: Some(blob_store),
        drop_repo: Some(drop_repo),
        drop_service: None,
        state_coordinator: Some(state_coordinator),
        drops_rate_limiter,
        demo_pay_rate_limiter,
    })
}

fn build_router_with_state(state: AppState) -> Router {
    let trace_layer = TraceLayer::new_for_http().make_span_with(|req: &Request<_>| {
        let scrubbed_uri = redact_sensitive_text(&req.uri().to_string());
        tracing::info_span!(
            "http_request",
            method = %req.method(),
            uri = %scrubbed_uri,
            version = ?req.version(),
        )
    });

    let post_drop_route = post(post_drop).layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES));
    let demo_pay_route = post(post_demo_pay).layer(DefaultBodyLimit::max(MAX_DEMO_PAY_BODY_BYTES));

    Router::new()
        .route("/api/config", get(get_config))
        .route("/api/drops", post_drop_route)
        .route("/api/drops/{id}", get(get_drop_metadata))
        .route("/api/drops/{id}/demo-pay", demo_pay_route)
        .route("/api/drops/{id}/events", get(get_drop_events))
        .route("/api/drops/{id}/preview", get(get_drop_preview))
        .route("/api/drops/{id}/ciphertext", get(get_drop_ciphertext))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(trace_layer)
        .with_state(state)
}

async fn get_config(State(state): State<AppState>) -> impl IntoResponse {
    let dto = state.config.to_public_dto();
    (
        [(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        )],
        Json(dto),
    )
}

async fn post_drop(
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
    let permit = drop_service.try_acquire_attestation_permit()?;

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

    let headers = [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
    ];

    Ok((StatusCode::CREATED, headers, Json(dto)).into_response())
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
    let new_len_u64 = (buf.len() as u64).checked_add(chunk.len() as u64).ok_or_else(|| {
        DomainError::PayloadTooLarge("uploaded file length overflowed".to_string())
    })?;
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

async fn get_drop_metadata(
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
    let headers = [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
    ];
    Ok((StatusCode::OK, headers, Json(metadata)).into_response())
}

async fn post_demo_pay(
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

    let body = to_bytes(body, MAX_DEMO_PAY_BODY_BYTES).await.map_err(|_| {
        ApiError::from(DomainError::PayloadTooLarge(
            "demo-pay request body exceeds 4 KiB ceiling".to_string(),
        ))
    })?;

    if !body.iter().all(u8::is_ascii_whitespace) {
        let parsed: serde_json::Value = serde_json::from_slice(&body).map_err(|err| {
            ApiError::from(DomainError::InvalidInput(format!(
                "invalid JSON body for demo-pay: {err}"
            )))
        })?;
        if !parsed.is_object() {
            return Err(ApiError::from(DomainError::InvalidInput(
                "demo-pay request body must be a JSON object".to_string(),
            )));
        }
    }

    drop_service.demo_pay(&id).await?;

    let resp_headers = [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
    ];
    Ok((
        StatusCode::ACCEPTED,
        resp_headers,
        Json(DemoPayResponseDto { status: "Inflight" }),
    )
        .into_response())
}

async fn get_drop_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (Some(drop_repo), Some(coordinator)) = (&state.drop_repo, &state.state_coordinator) else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop events stream is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let drop_id = DropId::parse(&id)
        .map_err(|_| ApiError::from(DomainError::NotFound("Requested drop was not found".to_string())))?;

    // Subscribe BEFORE querying SQLite snapshot so connect-window transitions are never lost (`AD-7`),
    // and capture the sequence cursor right before the read to discard pre-snapshot multi-transition history.
    let (mut broadcast_rx, _) = coordinator.subscribe_sequenced(&drop_id).await;
    let mut min_seq = coordinator.current_seq(&drop_id).await;

    let record = drop_repo
        .get_drop(&drop_id)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::from(DomainError::NotFound("Requested drop was not found".to_string()))
        })?;

    if is_ttl_expired(record.created_at, state.config.blob_ttl_secs, current_unix_secs()) {
        return Err(ApiError::from(DomainError::NotFound(
            "Requested drop has expired".to_string(),
        )));
    }

    let initial_event = DropStatusEvent::from_record(&record).map_err(ApiError::from)?;
    let initial_json = serde_json::to_string(&initial_event).map_err(|err| {
        ApiError::from(DomainError::Internal(format!(
            "failed to serialize initial SSE status event: {err}"
        )))
    })?;

    let (mpsc_tx, mpsc_rx) = mpsc::channel::<Result<Event, Infallible>>(32);
    if mpsc_tx
        .try_send(Ok(Event::default().event("status").data(initial_json)))
        .is_err()
    {
        return Err(ApiError::from(DomainError::Internal(
            "failed to enqueue initial SSE status snapshot".to_string(),
        )));
    }

    let drop_repo = Arc::clone(drop_repo);
    let coordinator = Arc::clone(coordinator);
    let blob_ttl_secs = state.config.blob_ttl_secs;
    let heartbeat_interval = coordinator.sse_heartbeat_interval();
    let created_at = record.created_at;

    tokio::spawn(async move {
        let mut last_sent = initial_event;
        let mut heartbeat = tokio::time::interval(heartbeat_interval);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        heartbeat.tick().await;

        let ttl_sleep = tokio::time::sleep(ttl_remaining_duration(created_at, blob_ttl_secs));
        tokio::pin!(ttl_sleep);

        loop {
            tokio::select! {
                biased;
                () = mpsc_tx.closed() => {
                    break;
                }
                _ = &mut ttl_sleep => {
                    if is_ttl_expired(created_at, blob_ttl_secs, current_unix_secs()) {
                        break;
                    }
                    let next = ttl_remaining_duration(created_at, blob_ttl_secs)
                        .max(Duration::from_millis(50));
                    ttl_sleep.as_mut().reset(tokio::time::Instant::now() + next);
                }
                recv_res = broadcast_rx.recv() => {
                    match recv_res {
                        Ok((seq, ev)) => {
                            if seq <= min_seq || is_terminal_status(last_sent.status) || ev == last_sent {
                                continue;
                            }
                            let Ok(json) = serde_json::to_string(&ev) else {
                                tracing::error!(drop_id = %drop_id, "failed to serialize live SSE status event");
                                break;
                            };
                            last_sent = ev;
                            if !send_sse_event_bounded(
                                &mpsc_tx,
                                Event::default().event("status").data(json),
                            )
                            .await
                            {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                drop_id = %drop_id,
                                skipped,
                                "SSE broadcast receiver lagged; resyncing from SQLite"
                            );
                            // Re-subscribe BEFORE querying SQLite so stale ring-buffer history is dropped
                            // while any transitions concurrent with the resync read are captured.
                            let (new_rx, resync_seq) = coordinator.subscribe_sequenced(&drop_id).await;
                            broadcast_rx = new_rx;
                            min_seq = resync_seq;

                            match drop_repo.get_drop(&drop_id).await {
                                Ok(Some(fresh)) => {
                                    if is_ttl_expired(fresh.created_at, blob_ttl_secs, current_unix_secs()) {
                                        break;
                                    }
                                    let resync_ev = match DropStatusEvent::from_record(&fresh) {
                                        Ok(ev) => ev,
                                        Err(err) => {
                                            let detail = redact_sensitive_text(&err.to_string());
                                            tracing::error!(
                                                drop_id = %drop_id,
                                                error = %detail,
                                                "SSE resync encountered corrupt drop record"
                                            );
                                            break;
                                        }
                                    };
                                    if !is_terminal_status(last_sent.status) && resync_ev != last_sent {
                                        let Ok(json) = serde_json::to_string(&resync_ev) else {
                                            tracing::error!(drop_id = %drop_id, "failed to serialize resynced SSE status event");
                                            break;
                                        };
                                        last_sent = resync_ev;
                                        if !send_sse_event_bounded(
                                            &mpsc_tx,
                                            Event::default().event("status").data(json),
                                        )
                                        .await
                                        {
                                            break;
                                        }
                                    }
                                }
                                Ok(None) => {
                                    break;
                                }
                                Err(err) => {
                                    let detail = redact_sensitive_text(&err.to_string());
                                    tracing::warn!(
                                        drop_id = %drop_id,
                                        error = %detail,
                                        "SSE resync SQLite query failed"
                                    );
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
                _ = heartbeat.tick() => {
                    if is_ttl_expired(created_at, blob_ttl_secs, current_unix_secs()) {
                        break;
                    }
                    match mpsc_tx.try_send(Ok(Event::default().event("heartbeat").data("{}"))) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            }
        }
    });

    let mut resp = Sse::new(ReceiverStream::new(mpsc_rx)).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

async fn get_drop_preview(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    serve_local_blob(state, id, LocalBlobKind::Preview).await
}

async fn get_drop_ciphertext(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    serve_local_blob(state, id, LocalBlobKind::Ciphertext).await
}

async fn serve_local_blob(
    state: AppState,
    raw_id: String,
    kind: LocalBlobKind,
) -> Result<Response, ApiError> {
    if state.config.storage_backend != StorageBackend::Local {
        return Err(ApiError::from(DomainError::NotFound(
            "Local blob delivery is disabled when STORAGE_BACKEND != local".to_string(),
        )));
    }

    let (Some(blob_store), Some(drop_repo)) = (&state.blob_store, &state.drop_repo) else {
        return Err(ApiError::from(DomainError::NotFound(
            "Requested drop blob was not found".to_string(),
        )));
    };

    let drop_id = DropId::parse(&raw_id)
        .map_err(|_| ApiError::from(DomainError::NotFound("Requested drop was not found".to_string())))?;

    let record = drop_repo
        .get_drop(&drop_id)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::from(DomainError::NotFound("Requested drop was not found".to_string()))
        })?;

    if is_ttl_expired(record.created_at, state.config.blob_ttl_secs, current_unix_secs()) {
        return Err(ApiError::from(DomainError::NotFound(
            "Requested drop has expired".to_string(),
        )));
    }

    let blob_stream = match kind {
        LocalBlobKind::Preview => {
            let canonical_ct = validate_preview_content_type(&record.preview_content_type)
                .map_err(|err| ApiError::from(DomainError::Internal(err.to_string())))?;
            blob_store
                .open_preview(&drop_id, &record.preview_object_key, canonical_ct)
                .await
                .map_err(map_persisted_blob_open_err)?
        }
        LocalBlobKind::Ciphertext => blob_store
            .open_ciphertext(&drop_id, &record.ciphertext_object_key)
            .await
            .map_err(map_persisted_blob_open_err)?,
    };

    let content_type_header = HeaderValue::from_str(&blob_stream.content_type).map_err(|err| {
        ApiError::from(DomainError::Internal(format!(
            "invalid persisted content_type '{}': {err}",
            blob_stream.content_type
        )))
    })?;

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, content_type_header);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    if let Some(len) = blob_stream.content_length
        && let Ok(len_header) = HeaderValue::from_str(&len.to_string())
    {
        headers.insert(header::CONTENT_LENGTH, len_header);
    }

    if matches!(kind, LocalBlobKind::Ciphertext)
        && let Ok(disposition) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}.enc\"",
            drop_id.as_str()
        ))
    {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }

    let stream = ReaderStream::with_capacity(blob_stream.reader, BLOB_STREAM_CHUNK_BYTES);
    Ok((StatusCode::OK, headers, Body::from_stream(stream)).into_response())
}

fn map_persisted_blob_open_err(err: DomainError) -> ApiError {
    match err {
        DomainError::InvalidInput(msg) => ApiError::from(DomainError::Internal(msg)),
        other => ApiError::from(other),
    }
}

fn is_terminal_status(status: DropStatus) -> bool {
    matches!(status, DropStatus::Settled | DropStatus::Cancelled)
}

async fn send_sse_event_bounded(tx: &mpsc::Sender<Result<Event, Infallible>>, ev: Event) -> bool {
    matches!(
        tokio::time::timeout(SSE_CLIENT_SEND_TIMEOUT, tx.send(Ok(ev))).await,
        Ok(Ok(()))
    )
}

fn ttl_remaining_duration(created_at: i64, blob_ttl_secs: u64) -> Duration {
    const MAX_SLEEP_SECS: u64 = 86_400 * 365;
    let ttl_secs = i64::try_from(blob_ttl_secs).unwrap_or(i64::MAX);
    let expires_at = created_at.saturating_add(ttl_secs);
    let remaining_secs = expires_at.saturating_sub(current_unix_secs());
    if remaining_secs <= 0 {
        Duration::ZERO
    } else {
        Duration::from_secs(
            u64::try_from(remaining_secs)
                .unwrap_or(MAX_SLEEP_SECS)
                .min(MAX_SLEEP_SECS),
        )
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

async fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "NOT_FOUND",
        "Requested API route was not found",
        None,
    )
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "METHOD_NOT_ALLOWED",
        "HTTP method not allowed",
        None,
    )
}
