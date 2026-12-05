use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceBuilder;
use tower_governor::GovernorLayer;
use tower_governor::errors::GovernorError;
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::key_extractor::KeyExtractor;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::error::ApiError;
use crate::openapi::ApiDoc;
use crate::routes::{accounts, costs, health, jobs, tenants};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    pub period_ms: u64,
    pub burst_size: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            period_ms: 100, // 10 req/s steady per key
            burst_size: 40,
        }
    }
}

/// Extracts a stable per-client rate-limit key from `X-Tenant-Id` + `X-Forwarded-For` / peer IP,
/// falling back cleanly for in-process `oneshot` tests without a socket `ConnectInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientKeyExtractor;

impl KeyExtractor for ClientKeyExtractor {
    type Key = String;

    fn extract<T>(&self, req: &axum::http::Request<T>) -> Result<Self::Key, GovernorError> {
        let tenant = req
            .headers()
            .get("x-tenant-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("anon");

        if let Some(xff) = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(format!("{tenant}:{xff}"));
        }

        if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            return Ok(format!("{tenant}:{}", addr.ip()));
        }

        Ok(format!("{tenant}:local"))
    }
}

pub(crate) fn build_openapi_router(state: Arc<AppState>) -> OpenApiRouter {
    OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health::healthz))
        .routes(routes!(health::readyz))
        .routes(routes!(tenants::get_me))
        .routes(routes!(tenants::create_tenant))
        .routes(routes!(accounts::create_onboarding_intent_handler))
        .routes(routes!(
            accounts::create_account_handler,
            accounts::list_accounts_handler
        ))
        .routes(routes!(accounts::get_account_handler))
        .routes(routes!(accounts::test_account_connection_handler))
        .routes(routes!(accounts::trigger_sync_handler))
        .routes(routes!(accounts::list_ingestion_runs_handler))
        .routes(routes!(costs::get_summary_handler))
        .routes(routes!(costs::get_timeseries_handler))
        .routes(routes!(costs::get_breakdown_handler))
        .routes(routes!(costs::export_costs_csv_handler))
        .routes(routes!(jobs::list_dead_letter_handler))
        .routes(routes!(jobs::replay_dead_letter_handler))
        .with_state(state)
}

async fn http_metrics_middleware(req: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = req.method().as_str().to_owned();
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| req.uri().path().to_owned());

    let response = next.run(req).await;
    let status = response.status().as_u16().to_string();
    let elapsed = start.elapsed().as_secs_f64();

    metrics::counter!(
        "gnom_http_requests_total",
        "method" => method.clone(),
        "path" => path.clone(),
        "status" => status
    )
    .increment(1);
    metrics::histogram!(
        "gnom_http_request_duration_seconds",
        "method" => method,
        "path" => path
    )
    .record(elapsed);

    response
}

fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    let origins: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o.trim()).ok())
        .collect();

    let allow_origin = if origins.is_empty() {
        AllowOrigin::list([HeaderValue::from_static("http://localhost:3000")])
    } else {
        AllowOrigin::list(origins)
    };

    CorsLayer::new()
        .allow_origin(allow_origin)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            AUTHORIZATION,
            CONTENT_TYPE,
            HeaderName::from_static("x-tenant-id"),
            HeaderName::from_static("idempotency-key"),
            HeaderName::from_static("x-request-id"),
        ])
        .expose_headers([HeaderName::from_static("x-request-id")])
        .max_age(Duration::from_secs(3600))
}

/// Builds the full production Axum API router with request IDs, tracing, HTTP metrics,
/// timeouts, 1 MiB body limit, explicit CORS allowlist, and RFC 7807 per-replica rate limiting.
pub fn build_api_router(
    state: Arc<AppState>,
    allowed_origins: &[String],
    rate_limit: RateLimitConfig,
) -> Router {
    let (router, _openapi) = build_openapi_router(state).split_for_parts();

    let governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .key_extractor(ClientKeyExtractor)
            .per_millisecond(rate_limit.period_ms.max(1))
            .burst_size(rate_limit.burst_size.max(1))
            .finish()
            .expect("valid governor rate limit config"),
    );

    let governor_layer = GovernorLayer::new(governor_conf).error_handler(|err| match err {
        GovernorError::TooManyRequests { wait_time, .. } => {
            let mut resp =
                ApiError::rate_limited(format!("rate limit exceeded; retry after {wait_time}s"))
                    .into_response();
            if let Ok(val) = HeaderValue::from_str(&wait_time.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, val);
            }
            resp
        }
        GovernorError::UnableToExtractKey => {
            ApiError::bad_request("unable to determine rate limit client key").into_response()
        }
        GovernorError::Other { msg, .. } => {
            ApiError::rate_limited(msg.unwrap_or_else(|| "rate limit error".to_owned()))
                .into_response()
        }
    });

    let x_request_id = HeaderName::from_static("x-request-id");

    router
        .layer(RequestBodyLimitLayer::new(1024 * 1024))
        .layer(governor_layer)
        .layer(middleware::from_fn(http_metrics_middleware))
        .layer(
            ServiceBuilder::new()
                .layer(SetRequestIdLayer::new(
                    x_request_id.clone(),
                    MakeRequestUuid,
                ))
                .layer(PropagateRequestIdLayer::new(x_request_id))
                .layer(TraceLayer::new_for_http())
                .layer(TimeoutLayer::with_status_code(
                    StatusCode::REQUEST_TIMEOUT,
                    Duration::from_secs(30),
                ))
                .layer(build_cors_layer(allowed_origins)),
        )
}

async fn metrics_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.prometheus {
        Some(handle) => (
            StatusCode::OK,
            [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
            handle.render(),
        )
            .into_response(),
        None => (
            StatusCode::OK,
            [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
            "# prometheus exporter not initialized\n".to_owned(),
        )
            .into_response(),
    }
}

/// Internal metrics listener router (binds on `127.0.0.1:9090` / private port, never exposed publicly).
pub fn build_metrics_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(state)
}
