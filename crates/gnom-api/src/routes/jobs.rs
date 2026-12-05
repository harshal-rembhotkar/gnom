use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use gnom_core::{JobId, JobRecord};
use gnom_db::TenantTx;
use gnom_db::audit::record_audit_event;
use gnom_db::jobs::{list_dead_letter_jobs, replay_dead_letter_job};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::routes::accounts::CursorPaginationQuery;
use crate::routes::{decode_cursor, encode_cursor};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeadLetterJobListResponse {
    pub items: Vec<JobRecord>,
    pub next_cursor: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/jobs/dead-letter",
    tag = "Operations",
    security(("bearer_auth" = [])),
    params(CursorPaginationQuery),
    responses(
        (status = 200, description = "Paginated dead-letter jobs for the tenant", body = DeadLetterJobListResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 403, description = "Forbidden (requires finops_admin or org_admin)", body = crate::error::ProblemDetails),
    )
)]
pub async fn list_dead_letter_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(query): Query<CursorPaginationQuery>,
) -> Result<Json<DeadLetterJobListResponse>, ApiError> {
    auth.require(auth.role.can_replay_dlq(), "inspect dead-letter jobs")?;
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_cursor)
        .transpose()
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?;
    let limit = query.limit.unwrap_or(25).clamp(1, 100);

    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    let (items, has_more) = list_dead_letter_jobs(&mut tx, cursor, limit)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let next_cursor = if has_more {
        items.last().map(|j| encode_cursor(j.created_at, j.id.0))
    } else {
        None
    };

    Ok(Json(DeadLetterJobListResponse { items, next_cursor }))
}

#[utoipa::path(
    post,
    path = "/api/v1/jobs/{id}/replay",
    tag = "Operations",
    security(("bearer_auth" = [])),
    params(
        ("id" = Uuid, Path, description = "Dead-letter job UUID")
    ),
    responses(
        (status = 200, description = "Dead-letter job re-queued for execution", body = JobRecord),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 403, description = "Forbidden (requires finops_admin or org_admin)", body = crate::error::ProblemDetails),
        (status = 404, description = "Dead-letter job not found", body = crate::error::ProblemDetails),
    )
)]
pub async fn replay_dead_letter_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<JobRecord>, ApiError> {
    auth.require(auth.role.can_replay_dlq(), "replay dead-letter job")?;
    let job_id = JobId(id);

    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    let replayed = replay_dead_letter_job(&mut tx, job_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?
        .ok_or_else(|| {
            ApiError::not_found("dead-letter job not found")
                .with_request_id(auth.request_id.clone())
        })?;

    record_audit_event(
        &mut tx,
        Some(auth.user_id),
        "job.dead_letter_replayed",
        "job",
        Some(&job_id.to_string()),
        &json!({ "job_type": replayed.job_type }),
        auth.request_id.as_deref(),
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok(Json(replayed))
}
