use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use gnom_aws::templates::{OnboardingTemplates, render_tier0_templates};
use gnom_core::validation::{generate_external_id, validate_aws_role_arn};
use gnom_core::{
    CloudAccount, CloudAccountId, CloudProvider, IngestionRun, JobRecord, LinkedAccount,
    PermissionProbeResult, PermissionTier, SyncStatus,
};
use gnom_db::TenantTx;
use gnom_db::accounts::{
    NewCloudAccount, consume_onboarding_intent, create_onboarding_intent, get_cloud_account,
    insert_cloud_account, list_cloud_accounts, list_linked_accounts, update_sync_status,
    upsert_linked_accounts,
};
use gnom_db::audit::record_audit_event;
use gnom_db::ingestion::list_ingestion_runs;
use gnom_db::jobs::{
    EnqueueJob, JOB_TYPE_BACKFILL_CE, JOB_TYPE_INCREMENTAL_CE, count_active_tenant_jobs,
    enqueue_job,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
use validator::Validate;

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::idempotency::{
    check_idempotent_replay, extract_idempotency_key, hash_request_payload,
    store_idempotent_response,
};
use crate::routes::{decode_cursor, encode_cursor};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OnboardingIntentResponse {
    pub intent_id: Uuid,
    pub provider: CloudProvider,
    pub permission_tier: PermissionTier,
    pub expires_at: DateTime<Utc>,
    pub templates: OnboardingTemplates,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Validate)]
pub struct CreateAccountRequest {
    pub intent_id: Uuid,
    #[validate(length(min = 2, max = 120))]
    pub display_name: String,
    #[validate(length(min = 20, max = 2048))]
    pub role_arn: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateAccountResponse {
    pub account: CloudAccount,
    pub probe: PermissionProbeResult,
    pub linked_accounts_discovered: usize,
    pub backfill_job: Option<JobRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
pub struct CursorPaginationQuery {
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountListResponse {
    pub items: Vec<CloudAccount>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountDetailResponse {
    pub account: CloudAccount,
    pub linked_accounts: Vec<LinkedAccount>,
    pub recent_ingestion_runs: Vec<IngestionRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TestConnectionResponse {
    pub account_id: CloudAccountId,
    pub sync_status: SyncStatus,
    pub probe: PermissionProbeResult,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct TriggerSyncRequest {
    #[serde(default)]
    pub mode: SyncMode,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Incremental,
    Backfill,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TriggerSyncResponse {
    pub account_id: CloudAccountId,
    pub mode: SyncMode,
    pub deduplicated: bool,
    pub job: Option<JobRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IngestionRunListResponse {
    pub items: Vec<IngestionRun>,
    pub next_cursor: Option<String>,
}

#[utoipa::path(
    post,
    path = "/api/v1/accounts/onboarding-intent",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    responses(
        (status = 201, description = "Generated 256-bit ExternalId and Tier 0 Terraform/CloudFormation templates", body = OnboardingIntentResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 403, description = "Forbidden", body = crate::error::ProblemDetails),
    )
)]
pub async fn create_onboarding_intent_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> Result<(StatusCode, Json<OnboardingIntentResponse>), ApiError> {
    auth.require(auth.role.can_manage_accounts(), "create onboarding intent")?;

    let external_id = generate_external_id();
    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let intent = create_onboarding_intent(
        &mut tx,
        CloudProvider::Aws,
        &external_id,
        PermissionTier::Tier0BillingRo,
        24,
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    record_audit_event(
        &mut tx,
        Some(auth.user_id),
        "account.onboarding_intent.created",
        "onboarding_intent",
        Some(&intent.id.to_string()),
        &json!({ "provider": "aws", "permission_tier": "tier0_billing_ro" }),
        auth.request_id.as_deref(),
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let templates = render_tier0_templates(&state.host_aws_account_id, &intent.external_id);
    Ok((
        StatusCode::CREATED,
        Json(OnboardingIntentResponse {
            intent_id: intent.id,
            provider: intent.provider,
            permission_tier: intent.permission_tier,
            expires_at: intent.expires_at,
            templates,
        }),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/accounts",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    request_body = CreateAccountRequest,
    responses(
        (status = 201, description = "AWS account verified, connected, and 12-month backfill job enqueued", body = CreateAccountResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 403, description = "Forbidden", body = crate::error::ProblemDetails),
        (status = 404, description = "Onboarding intent not found or expired", body = crate::error::ProblemDetails),
        (status = 409, description = "Duplicate account or Idempotency-Key conflict", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation error", body = crate::error::ProblemDetails),
        (status = 502, description = "AWS STS/Cost Explorer verification failed", body = crate::error::ProblemDetails),
    )
)]
pub async fn create_account_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    headers: HeaderMap,
    Json(req): Json<CreateAccountRequest>,
) -> Result<Response, ApiError> {
    auth.require(auth.role.can_manage_accounts(), "connect cloud account")?;
    req.validate()
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let role_arn = req.role_arn.trim().to_owned();
    let display_name = req.display_name.trim().to_owned();
    let arn_account_id = validate_aws_role_arn(&role_arn)
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let idem_key = extract_idempotency_key(&headers)
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?;
    let req_hash = hash_request_payload(&req)?;

    // Check idempotency and validate onboarding intent BEFORE holding a long DB transaction over AWS HTTP calls.
    let intent = {
        let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
            .await
            .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

        if let Some(replay) = check_idempotent_replay(&mut tx, idem_key.as_deref(), &req_hash)
            .await
            .map_err(|e| e.with_request_id(auth.request_id.clone()))?
        {
            tx.commit().await.ok();
            return Ok(replay);
        }

        // Read intent without consuming it yet so a transient AWS network error allows retry.
        let maybe_external: Option<String> = sqlx::query_scalar(
            "SELECT external_id FROM onboarding_intents
             WHERE tenant_id = $1 AND id = $2 AND used_at IS NULL AND expires_at > now()",
        )
        .bind(auth.tenant_id.0)
        .bind(req.intent_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| {
            ApiError::from(gnom_db::DbError::from(e)).with_request_id(auth.request_id.clone())
        })?;

        tx.commit().await.ok();
        maybe_external.ok_or_else(|| {
            ApiError::not_found("onboarding intent not found, expired, or already used")
                .with_request_id(auth.request_id.clone())
        })?
    };

    // Perform live STS AssumeRole + Cost Explorer + Organizations permission probe outside DB transaction.
    let probe = state
        .aws_verifier
        .verify_connection(&role_arn, &intent)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    if probe.aws_account_id != arn_account_id {
        return Err(ApiError::validation(
            "STS caller account ID did not match IAM role ARN account ID",
            Vec::new(),
        )
        .with_request_id(auth.request_id.clone()));
    }

    // Best-effort linked account discovery BEFORE opening the write DB transaction
    // so zero external AWS HTTP I/O runs while holding a PostgreSQL connection.
    let probe_account = CloudAccount {
        id: CloudAccountId::new(),
        tenant_id: auth.tenant_id,
        provider: CloudProvider::Aws,
        display_name: display_name.clone(),
        external_account_id: probe.aws_account_id.clone(),
        role_arn: role_arn.clone(),
        external_id: intent.clone(),
        permission_tier: PermissionTier::Tier0BillingRo,
        has_organizations_access: probe.has_organizations,
        export_config: json!({}),
        sync_status: SyncStatus::Pending,
        last_error: None,
        last_synced_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    let discovered = state
        .aws_verifier
        .discover_linked_accounts(&probe_account)
        .await
        .unwrap_or_default();

    // Atomically consume intent, insert account, linked accounts, backfill job, audit log & idempotency response.
    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    if let Some(replay) = check_idempotent_replay(&mut tx, idem_key.as_deref(), &req_hash)
        .await
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?
    {
        tx.commit().await.ok();
        return Ok(replay);
    }

    let consumed = consume_onboarding_intent(&mut tx, req.intent_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let account = insert_cloud_account(
        &mut tx,
        &NewCloudAccount {
            display_name,
            external_account_id: probe.aws_account_id.clone(),
            role_arn,
            external_id: consumed.external_id,
            permission_tier: consumed.permission_tier,
            has_organizations_access: probe.has_organizations,
            sync_status: SyncStatus::Pending,
        },
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    if !discovered.is_empty() {
        upsert_linked_accounts(&mut tx, account.id, &discovered)
            .await
            .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    }

    let backfill_job = enqueue_job(
        &mut tx,
        &EnqueueJob {
            job_type: JOB_TYPE_BACKFILL_CE.to_owned(),
            dedupe_key: Some(format!("backfill:{}", account.id)),
            payload: json!({
                "cloud_account_id": account.id.0,
                "months": 12
            }),
            traceparent: None,
            max_attempts: 5,
            run_after: Utc::now(),
        },
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    record_audit_event(
        &mut tx,
        Some(auth.user_id),
        "account.connected",
        "cloud_account",
        Some(&account.id.to_string()),
        &json!({
            "aws_account_id": account.external_account_id,
            "role_arn": account.role_arn,
            "has_organizations_access": account.has_organizations_access
        }),
        auth.request_id.as_deref(),
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let response_body = CreateAccountResponse {
        account,
        probe,
        linked_accounts_discovered: discovered.len(),
        backfill_job,
    };
    let response_json = serde_json::to_value(&response_body).map_err(|_| ApiError::internal())?;
    store_idempotent_response(
        &mut tx,
        idem_key.as_deref(),
        "POST",
        "/api/v1/accounts",
        &req_hash,
        StatusCode::CREATED,
        &response_json,
    )
    .await
    .map_err(|e| e.with_request_id(auth.request_id.clone()))?;

    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok((StatusCode::CREATED, Json(response_body)).into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/accounts",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    params(CursorPaginationQuery),
    responses(
        (status = 200, description = "Paginated list of connected cloud accounts", body = AccountListResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
    )
)]
pub async fn list_accounts_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(query): Query<CursorPaginationQuery>,
) -> Result<Json<AccountListResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "list cloud accounts")?;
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
    let (items, has_more) = list_cloud_accounts(&mut tx, cursor, limit)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let next_cursor = if has_more {
        items.last().map(|a| encode_cursor(a.created_at, a.id.0))
    } else {
        None
    };

    Ok(Json(AccountListResponse { items, next_cursor }))
}

#[utoipa::path(
    get,
    path = "/api/v1/accounts/{id}",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    params(
        ("id" = Uuid, Path, description = "Cloud account UUID")
    ),
    responses(
        (status = 200, description = "Cloud account detail with linked accounts and recent runs", body = AccountDetailResponse),
        (status = 404, description = "Cloud account not found", body = crate::error::ProblemDetails),
    )
)]
pub async fn get_account_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<AccountDetailResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "read cloud account")?;
    let account_id = CloudAccountId(id);

    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    let account = get_cloud_account(&mut tx, account_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?
        .ok_or_else(|| {
            ApiError::not_found("cloud account not found").with_request_id(auth.request_id.clone())
        })?;
    let linked_accounts = list_linked_accounts(&mut tx, account_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    let (recent_ingestion_runs, _) = list_ingestion_runs(&mut tx, account_id, None, 10)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok(Json(AccountDetailResponse {
        account,
        linked_accounts,
        recent_ingestion_runs,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/accounts/{id}/test-connection",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    params(
        ("id" = Uuid, Path, description = "Cloud account UUID")
    ),
    responses(
        (status = 200, description = "Connection probe succeeded", body = TestConnectionResponse),
        (status = 403, description = "Forbidden", body = crate::error::ProblemDetails),
        (status = 404, description = "Account not found", body = crate::error::ProblemDetails),
        (status = 502, description = "AWS AssumeRole or Cost Explorer check failed", body = crate::error::ProblemDetails),
    )
)]
pub async fn test_account_connection_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<TestConnectionResponse>, ApiError> {
    auth.require(
        auth.role.can_trigger_sync(),
        "test cloud account connection",
    )?;
    let account_id = CloudAccountId(id);

    let account = {
        let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
            .await
            .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
        let acc = get_cloud_account(&mut tx, account_id)
            .await
            .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?
            .ok_or_else(|| {
                ApiError::not_found("cloud account not found")
                    .with_request_id(auth.request_id.clone())
            })?;
        tx.commit().await.ok();
        acc
    };

    let probe_res = state
        .aws_verifier
        .verify_connection(&account.role_arn, &account.external_id)
        .await;

    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    match probe_res {
        Ok(probe) => {
            let next_status = if account.sync_status == SyncStatus::AuthError {
                if account.last_synced_at.is_some() {
                    SyncStatus::Healthy
                } else {
                    SyncStatus::Pending
                }
            } else {
                account.sync_status
            };
            update_sync_status(&mut tx, account_id, next_status, None, false)
                .await
                .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
            record_audit_event(
                &mut tx,
                Some(auth.user_id),
                "account.connection_tested",
                "cloud_account",
                Some(&account_id.to_string()),
                &json!({ "ok": true, "has_organizations": probe.has_organizations }),
                auth.request_id.as_deref(),
            )
            .await
            .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
            tx.commit()
                .await
                .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

            Ok(Json(TestConnectionResponse {
                account_id,
                sync_status: next_status,
                probe,
            }))
        }
        Err(err) => {
            let msg = err.to_string();
            update_sync_status(
                &mut tx,
                account_id,
                SyncStatus::AuthError,
                Some(&msg),
                false,
            )
            .await
            .ok();
            tx.commit().await.ok();
            Err(ApiError::from(err).with_request_id(auth.request_id.clone()))
        }
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/accounts/{id}/sync",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    params(
        ("id" = Uuid, Path, description = "Cloud account UUID")
    ),
    request_body = TriggerSyncRequest,
    responses(
        (status = 202, description = "Sync job enqueued or deduplicated against an in-flight sync", body = TriggerSyncResponse),
        (status = 403, description = "Forbidden", body = crate::error::ProblemDetails),
        (status = 404, description = "Account not found", body = crate::error::ProblemDetails),
        (status = 409, description = "Idempotency-Key payload conflict", body = crate::error::ProblemDetails),
        (status = 429, description = "Tenant concurrent sync quota exceeded", body = crate::error::ProblemDetails),
    )
)]
pub async fn trigger_sync_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Option<Json<TriggerSyncRequest>>,
) -> Result<Response, ApiError> {
    auth.require(auth.role.can_trigger_sync(), "trigger billing sync")?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let account_id = CloudAccountId(id);

    let idem_key = extract_idempotency_key(&headers)
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?;
    let req_hash = hash_request_payload(&json!({ "account_id": id, "mode": req.mode }))?;

    let mut tx = TenantTx::begin(&state.db_pool, auth.tenant_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    if let Some(replay) = check_idempotent_replay(&mut tx, idem_key.as_deref(), &req_hash)
        .await
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?
    {
        tx.commit().await.ok();
        return Ok(replay);
    }

    let _account = get_cloud_account(&mut tx, account_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?
        .ok_or_else(|| {
            ApiError::not_found("cloud account not found").with_request_id(auth.request_id.clone())
        })?;

    let active_jobs = count_active_tenant_jobs(&mut tx, None)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    if active_jobs >= state.max_concurrent_sync_jobs_per_tenant {
        return Err(ApiError::rate_limited(format!(
            "tenant concurrent job quota ({}) reached",
            state.max_concurrent_sync_jobs_per_tenant
        ))
        .with_request_id(auth.request_id.clone()));
    }

    let (job_type, dedupe_key, payload) = match req.mode {
        SyncMode::Incremental => (
            JOB_TYPE_INCREMENTAL_CE.to_owned(),
            format!("incremental:{account_id}"),
            json!({ "cloud_account_id": account_id.0 }),
        ),
        SyncMode::Backfill => (
            JOB_TYPE_BACKFILL_CE.to_owned(),
            format!("backfill:{account_id}"),
            json!({ "cloud_account_id": account_id.0, "months": 12 }),
        ),
    };

    let job = enqueue_job(
        &mut tx,
        &EnqueueJob {
            job_type,
            dedupe_key: Some(dedupe_key),
            payload,
            traceparent: None,
            max_attempts: 5,
            run_after: Utc::now(),
        },
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let deduplicated = job.is_none();
    record_audit_event(
        &mut tx,
        Some(auth.user_id),
        "account.sync_triggered",
        "cloud_account",
        Some(&account_id.to_string()),
        &json!({ "mode": req.mode, "deduplicated": deduplicated }),
        auth.request_id.as_deref(),
    )
    .await
    .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let response_body = TriggerSyncResponse {
        account_id,
        mode: req.mode,
        deduplicated,
        job,
    };
    let response_json = serde_json::to_value(&response_body).map_err(|_| ApiError::internal())?;
    let path = format!("/api/v1/accounts/{id}/sync");
    store_idempotent_response(
        &mut tx,
        idem_key.as_deref(),
        "POST",
        &path,
        &req_hash,
        StatusCode::ACCEPTED,
        &response_json,
    )
    .await
    .map_err(|e| e.with_request_id(auth.request_id.clone()))?;

    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok((StatusCode::ACCEPTED, Json(response_body)).into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/accounts/{id}/ingestion-runs",
    tag = "Accounts",
    security(("bearer_auth" = [])),
    params(
        ("id" = Uuid, Path, description = "Cloud account UUID"),
        CursorPaginationQuery
    ),
    responses(
        (status = 200, description = "Paginated list of ingestion runs", body = IngestionRunListResponse),
        (status = 404, description = "Account not found", body = crate::error::ProblemDetails),
    )
)]
pub async fn list_ingestion_runs_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Query(query): Query<CursorPaginationQuery>,
) -> Result<Json<IngestionRunListResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "list ingestion runs")?;
    let account_id = CloudAccountId(id);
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
    let exists = get_cloud_account(&mut tx, account_id)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    if exists.is_none() {
        return Err(
            ApiError::not_found("cloud account not found").with_request_id(auth.request_id.clone())
        );
    }

    let (items, has_more) = list_ingestion_runs(&mut tx, account_id, cursor, limit)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let next_cursor = if has_more {
        items.last().map(|r| encode_cursor(r.started_at, r.id.0))
    } else {
        None
    };

    Ok(Json(IngestionRunListResponse { items, next_cursor }))
}
