use std::sync::Arc;

use gnom_core::traits::AccountVerifier;
use gnom_cost::CostService;
use metrics_exporter_prometheus::PrometheusHandle;
use sqlx::PgPool;

use crate::auth::OidcVerifier;

pub struct AppState {
    pub db_pool: PgPool,
    pub cost_service: CostService,
    pub aws_verifier: Arc<dyn AccountVerifier>,
    pub oidc: Arc<OidcVerifier>,
    pub host_aws_account_id: String,
    pub max_concurrent_sync_jobs_per_tenant: i64,
    pub daily_ce_quota_per_account: i32,
    pub prometheus: Option<PrometheusHandle>,
}
