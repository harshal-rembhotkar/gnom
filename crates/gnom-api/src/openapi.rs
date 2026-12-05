use std::sync::Arc;

use gnom_aws::templates::OnboardingTemplates;
use gnom_core::error::FieldError;
use gnom_core::traits::AccountVerifier;
use gnom_core::{
    CloudAccount, CloudAccountId, CloudProvider, CostBasis, CostSliceType, CostSourceType,
    CurrencyCode, IngestionRun, IngestionRunId, IngestionRunKind, IngestionRunStatus, JobId,
    JobRecord, JobStatus, LinkedAccount, PermissionProbeResult, PermissionTier,
    ReconciliationStatus, Role, SyncStatus, Tenant, TenantId, TenantMembership, User, UserId,
};
use gnom_cost::{
    BreakdownItem, CostBreakdownResponse, CostSummaryResponse, CostTimeseriesResponse,
    DailyCostPoint, ForecastEstimate, PeriodDelta,
};
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::error::ProblemDetails;
use crate::router::build_openapi_router;
use crate::routes::accounts::{
    AccountDetailResponse, AccountListResponse, CreateAccountRequest, CreateAccountResponse,
    IngestionRunListResponse, OnboardingIntentResponse, SyncMode, TestConnectionResponse,
    TriggerSyncRequest, TriggerSyncResponse,
};
use crate::routes::health::{HealthResponse, ReadinessResponse};
use crate::routes::jobs::DeadLetterJobListResponse;
use crate::routes::tenants::{CreateTenantRequest, MeResponse};
use crate::state::AppState;

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer_auth",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("JWT")
                        .description(Some(
                            "OIDC JWT signed by configured IdP (Keycloak in local dev, standards-compliant OIDC in production)",
                        ))
                        .build(),
                ),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "gnom Cloud Cost Intelligence API",
        version = "1.0.0",
        description = "Production multi-tenant AWS cloud cost intelligence REST API (Milestone 1). Financial quantities are encoded as exact Decimal strings."
    ),
    modifiers(&SecurityAddon),
    components(schemas(
        ProblemDetails,
        FieldError,
        HealthResponse,
        ReadinessResponse,
        MeResponse,
        CreateTenantRequest,
        Tenant,
        User,
        TenantMembership,
        TenantId,
        UserId,
        CloudAccountId,
        IngestionRunId,
        JobId,
        Role,
        CloudProvider,
        CostBasis,
        CostSourceType,
        CostSliceType,
        CurrencyCode,
        PermissionTier,
        SyncStatus,
        ReconciliationStatus,
        JobStatus,
        IngestionRunKind,
        IngestionRunStatus,
        CloudAccount,
        LinkedAccount,
        IngestionRun,
        JobRecord,
        PermissionProbeResult,
        OnboardingTemplates,
        OnboardingIntentResponse,
        CreateAccountRequest,
        CreateAccountResponse,
        AccountListResponse,
        AccountDetailResponse,
        TestConnectionResponse,
        SyncMode,
        TriggerSyncRequest,
        TriggerSyncResponse,
        IngestionRunListResponse,
        DeadLetterJobListResponse,
        CostSummaryResponse,
        CostTimeseriesResponse,
        CostBreakdownResponse,
        DailyCostPoint,
        BreakdownItem,
        PeriodDelta,
        ForecastEstimate,
    )),
    tags(
        (name = "Health", description = "Liveness and readiness endpoints"),
        (name = "Identity", description = "OIDC user profile and organization management"),
        (name = "Accounts", description = "Least-privilege AWS AssumeRole onboarding and sync controls"),
        (name = "Costs", description = "Deterministic Decimal cost analytics and CSV exports"),
        (name = "Operations", description = "Dead-letter job inspection and replay"),
    )
)]
pub struct ApiDoc;

struct NoopAccountVerifier;

impl AccountVerifier for NoopAccountVerifier {
    fn verify_connection<'a>(
        &'a self,
        _role_arn: &'a str,
        _external_id: &'a str,
    ) -> gnom_core::traits::BoxFuture<'a, Result<PermissionProbeResult, gnom_core::DomainError>>
    {
        Box::pin(async { Err(gnom_core::DomainError::Internal("openapi dummy".to_owned())) })
    }

    fn discover_linked_accounts<'a>(
        &'a self,
        _account: &'a CloudAccount,
    ) -> gnom_core::traits::BoxFuture<'a, Result<Vec<LinkedAccount>, gnom_core::DomainError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Builds the complete OpenAPI 3.1 specification directly from the live Axum route definitions.
pub fn build_openapi() -> utoipa::openapi::OpenApi {
    // Lazy PgPool performs zero network I/O and allows offline deterministic OpenAPI generation.
    let lazy_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://gnom_app:unused@127.0.0.1:5432/gnom")
        .expect("lazy postgres url parses");
    let cost_service = gnom_cost::CostService::new(lazy_pool.clone());
    let oidc = Arc::new(
        crate::auth::OidcVerifier::new(crate::auth::OidcConfig {
            issuer_url: "https://auth.example.com/realms/gnom".to_owned(),
            audience: "gnom-api".to_owned(),
            jwks_uri_override: None,
        })
        .expect("valid dummy oidc config"),
    );

    let dummy_state = Arc::new(AppState {
        db_pool: lazy_pool,
        cost_service,
        aws_verifier: Arc::new(NoopAccountVerifier),
        oidc,
        host_aws_account_id: "000000000000".to_owned(),
        max_concurrent_sync_jobs_per_tenant: 5,
        daily_ce_quota_per_account: 200,
        prometheus: None,
    });

    let (_router, openapi) = build_openapi_router(dummy_state).split_for_parts();
    openapi
}
