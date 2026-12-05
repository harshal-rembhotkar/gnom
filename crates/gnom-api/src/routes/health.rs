use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub service: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReadinessResponse {
    pub status: String,
    pub database: String,
}

#[utoipa::path(
    get,
    path = "/healthz",
    tag = "Health",
    responses(
        (status = 200, description = "Service liveness OK", body = HealthResponse),
    )
)]
pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        service: "gnom-api".to_owned(),
    })
}

#[utoipa::path(
    get,
    path = "/readyz",
    tag = "Health",
    responses(
        (status = 200, description = "Service readiness OK", body = ReadinessResponse),
        (status = 503, description = "Database unavailable", body = crate::error::ProblemDetails),
    )
)]
pub async fn readyz(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ReadinessResponse>, ApiError> {
    let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.db_pool)
        .await;

    match db_ok {
        Ok(_) => Ok(Json(ReadinessResponse {
            status: "ready".to_owned(),
            database: "connected".to_owned(),
        })),
        Err(err) => {
            tracing::error!(error = %err, "readiness probe database check failed");
            Err(ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                problem_type: "https://gnom.dev/problems/not-ready",
                title: "Service Unavailable",
                detail: "database connection check failed".to_owned(),
                errors: Vec::new(),
                request_id: None,
            })
        }
    }
}
