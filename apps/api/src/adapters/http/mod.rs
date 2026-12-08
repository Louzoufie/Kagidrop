//! Axum HTTP router and canonical routes (`AD-1`, `AD-10`, `AD-12`).

pub mod dashboard;
pub mod error;
pub mod rate_limit;

mod blobs;
mod drops;
mod events;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use tokio::sync::{Semaphore, watch};
use tower_http::trace::TraceLayer;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use crate::application::drop_service::DropService;
use crate::application::state_coordinator::{
    DropStateCoordinator, current_unix_secs, is_ttl_expired,
};
use crate::application::telemetry_service::TelemetryService;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropRecord};
use crate::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use error::ApiError;
use rate_limit::IpRateLimiter;

/// 265 MiB multipart framing ceiling matching Caddy's `max_size` (`AD-4`, `NFR-7`).
pub const MAX_MULTIPART_BODY_BYTES: usize = 265 * 1024 * 1024;
pub const DEFAULT_MAX_CONCURRENT_SSE_CONNECTIONS: usize = 256;
pub const DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS: usize = 32;
/// Per-IP rate budget for `GET /api/dashboard/telemetry` (must keep burst > `DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS`).
pub const TELEMETRY_RATE_LIMIT_PER_MIN: u32 = 120;
pub const TELEMETRY_RATE_LIMIT_BURST: u32 = 60;

/// Dependency container configuring the Axum HTTP router via [`build_router_with_deps`].
#[derive(Clone)]
pub struct RouterDeps {
    pub config: Arc<AppConfig>,
    pub blob_store: Option<Arc<dyn BlobStore>>,
    pub drop_repo: Option<Arc<dyn DropRepository>>,
    pub drop_service: Option<Arc<DropService>>,
    pub telemetry_service: Option<Arc<TelemetryService>>,
    pub state_coordinator: Option<Arc<DropStateCoordinator>>,
    pub shutdown_rx: Option<watch::Receiver<bool>>,
    pub max_sse_connections: usize,
}

impl RouterDeps {
    /// Creates a minimal [`RouterDeps`] serving only `/api/config` and JSON error fallbacks.
    #[must_use]
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            blob_store: None,
            drop_repo: None,
            drop_service: None,
            telemetry_service: None,
            state_coordinator: None,
            shutdown_rx: None,
            max_sse_connections: DEFAULT_MAX_CONCURRENT_SSE_CONNECTIONS,
        }
    }

    /// Attaches `BlobStore` and `DropRepository`.
    #[must_use]
    pub fn with_storage(
        mut self,
        blob_store: Arc<dyn BlobStore>,
        drop_repo: Arc<dyn DropRepository>,
    ) -> Self {
        self.blob_store = Some(blob_store);
        self.drop_repo = Some(drop_repo);
        self
    }

    /// Attaches a configured `DropService` and shares its [`DropStateCoordinator`].
    #[must_use]
    pub fn with_drop_service(mut self, drop_service: Arc<DropService>) -> Self {
        self.state_coordinator = Some(Arc::clone(drop_service.state_coordinator()));
        self.drop_service = Some(drop_service);
        self
    }

    /// Attaches an explicit [`TelemetryService`] for `/api/dashboard/*` routes.
    #[must_use]
    pub fn with_telemetry_service(mut self, telemetry_service: Arc<TelemetryService>) -> Self {
        self.telemetry_service = Some(telemetry_service);
        self
    }

    /// Attaches an explicit [`DropStateCoordinator`].
    #[must_use]
    pub fn with_coordinator(mut self, state_coordinator: Arc<DropStateCoordinator>) -> Self {
        self.state_coordinator = Some(state_coordinator);
        self
    }

    /// Wires a graceful shutdown signal so open SSE streams terminate on `SIGTERM`/`Ctrl+C`.
    #[must_use]
    pub fn with_shutdown_rx(mut self, shutdown_rx: watch::Receiver<bool>) -> Self {
        self.shutdown_rx = Some(shutdown_rx);
        self
    }

    /// Caps concurrent open SSE connections (`HTTP 429 RATE_LIMITED` when exhausted).
    #[must_use]
    pub fn with_max_sse_connections(mut self, max_sse_connections: usize) -> Self {
        self.max_sse_connections = max_sse_connections.max(1);
        self
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub blob_store: Option<Arc<dyn BlobStore>>,
    pub drop_repo: Option<Arc<dyn DropRepository>>,
    pub drop_service: Option<Arc<DropService>>,
    pub telemetry_service: Option<Arc<TelemetryService>>,
    pub state_coordinator: Option<Arc<DropStateCoordinator>>,
    pub shutdown_rx: Option<watch::Receiver<bool>>,
    pub drops_rate_limiter: Arc<IpRateLimiter>,
    pub demo_pay_rate_limiter: Arc<IpRateLimiter>,
    pub lifecycle_rate_limiter: Arc<IpRateLimiter>,
    pub telemetry_rate_limiter: Arc<IpRateLimiter>,
    pub sse_connection_semaphore: Arc<Semaphore>,
    pub telemetry_semaphore: Arc<Semaphore>,
}

struct RateLimiters {
    drops: Arc<IpRateLimiter>,
    demo_pay: Arc<IpRateLimiter>,
    lifecycle: Arc<IpRateLimiter>,
    telemetry: Arc<IpRateLimiter>,
}

fn build_rate_limiters(config: &AppConfig) -> RateLimiters {
    RateLimiters {
        drops: Arc::new(IpRateLimiter::new(
            config.rate_limit_drops_per_min,
            config.rate_limit_drops_burst,
        )),
        demo_pay: Arc::new(IpRateLimiter::new(
            config.rate_limit_demo_pay_per_min,
            config.rate_limit_demo_pay_burst,
        )),
        lifecycle: Arc::new(IpRateLimiter::new(
            config.rate_limit_demo_pay_per_min,
            config.rate_limit_demo_pay_burst,
        )),
        telemetry: Arc::new(IpRateLimiter::new(
            TELEMETRY_RATE_LIMIT_PER_MIN,
            TELEMETRY_RATE_LIMIT_BURST,
        )),
    }
}

/// Builds the canonical Axum HTTP router from explicit [`RouterDeps`].
pub fn build_router_with_deps(deps: RouterDeps) -> Router {
    let limiters = build_rate_limiters(&deps.config);
    let telemetry_service = deps.telemetry_service.or_else(|| {
        deps.drop_service.as_ref().map(|ds| {
            let repo = deps.drop_repo.as_ref().unwrap_or_else(|| ds.drop_repo());
            Arc::new(TelemetryService::new(
                Arc::clone(ds.fiber_gateway()),
                Arc::clone(repo),
                Arc::clone(ds.rebalance_lock()),
                deps.config.rebalancer_mode,
            ))
        })
    });
    build_router_with_state(AppState {
        config: deps.config,
        blob_store: deps.blob_store,
        drop_repo: deps.drop_repo,
        drop_service: deps.drop_service,
        telemetry_service,
        state_coordinator: deps.state_coordinator,
        shutdown_rx: deps.shutdown_rx,
        drops_rate_limiter: limiters.drops,
        demo_pay_rate_limiter: limiters.demo_pay,
        lifecycle_rate_limiter: limiters.lifecycle,
        telemetry_rate_limiter: limiters.telemetry,
        sse_connection_semaphore: Arc::new(Semaphore::new(deps.max_sse_connections.max(1))),
        telemetry_semaphore: Arc::new(Semaphore::new(DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS)),
    })
}

/// Builds the Axum router with `GET /api/config`, scrubbed HTTP tracing, and canonical JSON fallbacks.
pub fn build_router(config: Arc<AppConfig>) -> Router {
    build_router_with_deps(RouterDeps::new(config))
}

/// Builds the Axum router wired with `BlobStore` and `DropRepository` for Emergency Cut #1 streaming.
pub fn build_router_with_storage(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
) -> Router {
    build_router_with_deps(RouterDeps::new(config).with_storage(blob_store, drop_repo))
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
    build_router_with_deps(
        RouterDeps::new(config)
            .with_storage(blob_store, drop_repo)
            .with_drop_service(drop_service),
    )
}

/// Builds the router wired with `BlobStore`, `DropRepository`, and an explicit `DropStateCoordinator`
/// (useful for SSE-focused integration tests without `FiberGateway`).
pub fn build_router_with_coordinator(
    config: Arc<AppConfig>,
    blob_store: Arc<dyn BlobStore>,
    drop_repo: Arc<dyn DropRepository>,
    state_coordinator: Arc<DropStateCoordinator>,
) -> Router {
    build_router_with_deps(
        RouterDeps::new(config)
            .with_storage(blob_store, drop_repo)
            .with_coordinator(state_coordinator),
    )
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

    let post_drop_route = post(drops::post_drop).layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES));
    let demo_pay_route =
        post(drops::post_demo_pay).layer(DefaultBodyLimit::max(drops::MAX_ACTION_BODY_BYTES));
    let demo_timeout_route =
        post(drops::post_demo_timeout).layer(DefaultBodyLimit::max(drops::MAX_ACTION_BODY_BYTES));
    let cancel_route =
        post(drops::post_cancel_drop).layer(DefaultBodyLimit::max(drops::MAX_ACTION_BODY_BYTES));
    let reissue_route =
        post(drops::post_reissue_drop).layer(DefaultBodyLimit::max(drops::MAX_ACTION_BODY_BYTES));
    let reset_channels_route = post(dashboard::reset_channels)
        .layer(DefaultBodyLimit::max(drops::MAX_ACTION_BODY_BYTES));

    Router::new()
        .route("/api/config", get(get_config))
        .route("/api/demo-drops", get(drops::get_demo_drops))
        .route("/api/dashboard/telemetry", get(dashboard::get_telemetry))
        .route("/api/dashboard/reset-channels", reset_channels_route)
        .route("/api/drops", post_drop_route)
        .route("/api/drops/{id}", get(drops::get_drop_metadata))
        .route("/api/drops/{id}/demo-pay", demo_pay_route)
        .route("/api/drops/{id}/demo-timeout", demo_timeout_route)
        .route("/api/drops/{id}/cancel", cancel_route)
        .route("/api/drops/{id}/reissue", reissue_route)
        .route("/api/drops/{id}/events", get(events::get_drop_events))
        .route("/api/drops/{id}/preview", get(blobs::get_drop_preview))
        .route("/api/drops/{id}/ciphertext", get(blobs::get_drop_ciphertext))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(trace_layer)
        .with_state(state)
}

pub(super) async fn load_active_drop(
    drop_repo: &Arc<dyn DropRepository>,
    drop_id: &DropId,
    blob_ttl_secs: u64,
) -> Result<DropRecord, ApiError> {
    let record = drop_repo
        .get_drop(drop_id)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::from(DomainError::NotFound(
                "Requested drop was not found".to_string(),
            ))
        })?;

    if is_ttl_expired(record.created_at, blob_ttl_secs, current_unix_secs()) {
        return Err(ApiError::from(DomainError::NotFound(
            "Requested drop has expired".to_string(),
        )));
    }

    Ok(record)
}

pub(super) fn no_store_headers() -> [(HeaderName, HeaderValue); 2] {
    [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
    ]
}

async fn get_config(State(state): State<AppState>) -> impl IntoResponse {
    let dto = state.config.to_public_dto();
    (no_store_headers(), Json(dto))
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
