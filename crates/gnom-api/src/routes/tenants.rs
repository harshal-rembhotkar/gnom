use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use gnom_core::validation::validate_tenant_slug;
use gnom_core::{Tenant, TenantMembership, User};
use gnom_db::TenantTx;
use gnom_db::audit::record_audit_event;
use gnom_db::tenants::{create_tenant_with_admin, list_user_tenants};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use validator::Validate;

use crate::auth::VerifiedIdentity;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MeResponse {
    pub user: User,
    pub memberships: Vec<TenantMembership>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Validate)]
pub struct CreateTenantRequest {
    #[validate(length(min = 3, max = 63))]
    pub slug: String,
    #[validate(length(min = 2, max = 120))]
    pub name: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/me",
    tag = "Identity",
    security(("bearer_auth" = [])),
    responses(
        (status = 200, description = "Authenticated user profile and tenant memberships", body = MeResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
    )
)]
pub async fn get_me(
    State(state): State<Arc<AppState>>,
    identity: VerifiedIdentity,
) -> Result<Json<MeResponse>, ApiError> {
    let memberships = list_user_tenants(&state.db_pool, &identity.user.oidc_subject)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;

    Ok(Json(MeResponse {
        user: identity.user,
        memberships,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/tenants",
    tag = "Identity",
    security(("bearer_auth" = [])),
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "Organization created and caller assigned org_admin", body = Tenant),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 409, description = "Slug already exists", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation error", body = crate::error::ProblemDetails),
    )
)]
pub async fn create_tenant(
    State(state): State<Arc<AppState>>,
    identity: VerifiedIdentity,
    Json(req): Json<CreateTenantRequest>,
) -> Result<(StatusCode, Json<Tenant>), ApiError> {
    req.validate()
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;
    let slug = req.slug.trim().to_ascii_lowercase();
    let name = req.name.trim().to_owned();
    validate_tenant_slug(&slug)
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;

    let tenant = create_tenant_with_admin(&state.db_pool, &slug, &name, identity.user.id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;

    let mut tx = TenantTx::begin(&state.db_pool, tenant.id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;
    record_audit_event(
        &mut tx,
        Some(identity.user.id),
        "tenant.created",
        "tenant",
        Some(&tenant.id.to_string()),
        &json!({ "slug": tenant.slug, "name": tenant.name }),
        identity.request_id.as_deref(),
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(identity.request_id.clone()))?;

    Ok((StatusCode::CREATED, Json(tenant)))
}
