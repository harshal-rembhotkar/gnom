use std::future::Future;
use std::pin::Pin;

use chrono::NaiveDate;

use crate::error::DomainError;
use crate::models::{CloudAccount, CostDailyFact, LinkedAccount, PermissionProbeResult};
use crate::types::{CostSliceType, IngestionRunId};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Quota callback invoked prior to every billable upstream cloud API page request.
pub type QuotaGuard<'a> = Box<dyn FnMut() -> BoxFuture<'a, Result<(), DomainError>> + Send + 'a>;

/// Provider-agnostic billing ingestion contract (M1 Cost Explorer, M2 FOCUS/CUR, future GCP/Azure).
pub trait BillingSource: Send + Sync {
    fn fetch_daily_slice<'a>(
        &'a self,
        account: &'a CloudAccount,
        ingestion_run_id: IngestionRunId,
        window_start: NaiveDate,
        window_end: NaiveDate,
        slice_type: CostSliceType,
        quota_guard: &'a mut (dyn FnMut() -> BoxFuture<'a, Result<(), DomainError>> + Send),
    ) -> BoxFuture<'a, Result<Vec<CostDailyFact>, DomainError>>;
}

/// Provider-agnostic account verification & org discovery contract.
pub trait AccountVerifier: Send + Sync {
    fn verify_connection<'a>(
        &'a self,
        role_arn: &'a str,
        external_id: &'a str,
    ) -> BoxFuture<'a, Result<PermissionProbeResult, DomainError>>;

    fn discover_linked_accounts<'a>(
        &'a self,
        account: &'a CloudAccount,
    ) -> BoxFuture<'a, Result<Vec<LinkedAccount>, DomainError>>;
}

/// Forward-compatible M3 resource inventory trait (implemented in M3; defined upfront to prevent rewrites).
pub trait InventorySource: Send + Sync {
    fn provider_name(&self) -> &'static str;
}

/// Forward-compatible M3 native provider recommendation trait (AWS COH / future GCP Recommender).
pub trait RecommendationSource: Send + Sync {
    fn provider_name(&self) -> &'static str;
}
