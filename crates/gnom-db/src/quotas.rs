use chrono::Utc;
use gnom_core::{CloudAccountId, DomainError};

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

pub const API_COST_EXPLORER_GET_COST: &str = "ce:GetCostAndUsage";

/// Atomically increments per-account daily upstream API call count and enforces a hard cap
/// inside PostgreSQL so Cost Explorer `$0.01/request` fees cannot run away across replicas.
pub async fn consume_daily_api_quota(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    api_name: &str,
    daily_limit: i32,
) -> Result<i32, DbError> {
    let tenant_id = tx.tenant_id();
    let today = Utc::now().date_naive();

    let count: i32 = sqlx::query_scalar(
        "INSERT INTO account_daily_api_usage (
            tenant_id, cloud_account_id, usage_date, api_name, request_count, updated_at
         )
         VALUES ($1, $2, $3, $4, 1, now())
         ON CONFLICT (tenant_id, cloud_account_id, usage_date, api_name) DO UPDATE
            SET request_count = account_daily_api_usage.request_count + 1,
                updated_at = now()
         RETURNING request_count",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(today)
    .bind(api_name)
    .fetch_one(tx.conn())
    .await?;

    if count > daily_limit {
        return Err(DbError::Domain(DomainError::QuotaExceeded(format!(
            "daily quota exceeded for {api_name} on account {account_id} (limit={daily_limit})"
        ))));
    }

    Ok(count)
}
