use chrono::{DateTime, NaiveDate, Utc};
use gnom_core::{
    CloudAccountId, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode, DomainError,
};
use rust_decimal::Decimal;
use sqlx::Row;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

#[derive(Debug, Clone)]
pub struct DailyPointRow {
    pub usage_date: NaiveDate,
    pub currency_code: CurrencyCode,
    pub billed_cost: Decimal,
    pub effective_cost: Decimal,
}

#[derive(Debug, Clone)]
pub struct DimensionTotalRow {
    pub dimension_key: String,
    pub currency_code: CurrencyCode,
    pub billed_cost: Decimal,
    pub effective_cost: Decimal,
}

#[derive(Debug, Clone)]
pub struct SliceWindowSum {
    pub slice_type: CostSliceType,
    pub currency_code: CurrencyCode,
    pub billed_sum: Decimal,
    pub effective_sum: Decimal,
    pub row_count: i64,
}

/// Idempotently upserts a slice of daily facts within the active tenant transaction.
/// Uses the deterministic composite PK so replays and billing restatements never duplicate rows.
pub async fn upsert_cost_daily_facts(
    tx: &mut TenantTx<'_>,
    facts: &[CostDailyFact],
) -> Result<i64, DbError> {
    let tenant_id = tx.tenant_id();
    let mut written: i64 = 0;

    for fact in facts {
        if fact.tenant_id != tenant_id {
            return Err(DbError::Domain(DomainError::Forbidden(
                "fact tenant_id does not match active TenantTx".to_owned(),
            )));
        }

        sqlx::query(
            "INSERT INTO cost_daily_facts (
                tenant_id, cloud_account_id, provider, source_type, slice_type,
                usage_date, sub_account_id, service_category, service_name,
                region_id, charge_category, currency_code,
                billed_cost, effective_cost, list_cost, usage_quantity,
                provider_metadata, ingestion_run_id, updated_at
             )
             VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9,
                $10, $11, $12,
                $13, $14, $15, $16,
                $17, $18, now()
             )
             ON CONFLICT (
                tenant_id, cloud_account_id, source_type, slice_type,
                usage_date, sub_account_id, service_name, region_id,
                charge_category, currency_code
             ) DO UPDATE SET
                service_category = EXCLUDED.service_category,
                billed_cost = EXCLUDED.billed_cost,
                effective_cost = EXCLUDED.effective_cost,
                list_cost = EXCLUDED.list_cost,
                usage_quantity = EXCLUDED.usage_quantity,
                provider_metadata = EXCLUDED.provider_metadata,
                ingestion_run_id = EXCLUDED.ingestion_run_id,
                updated_at = now()",
        )
        .bind(fact.tenant_id.0)
        .bind(fact.cloud_account_id.0)
        .bind(fact.provider.as_str())
        .bind(fact.source_type.as_str())
        .bind(fact.slice_type.as_str())
        .bind(fact.usage_date)
        .bind(&fact.sub_account_id)
        .bind(&fact.service_category)
        .bind(&fact.service_name)
        .bind(&fact.region_id)
        .bind(&fact.charge_category)
        .bind(fact.currency_code.as_str())
        .bind(fact.billed_cost)
        .bind(fact.effective_cost)
        .bind(fact.list_cost)
        .bind(fact.usage_quantity)
        .bind(&fact.provider_metadata)
        .bind(fact.ingestion_run_id.0)
        .execute(tx.conn())
        .await?;

        written += 1;
    }

    Ok(written)
}

/// Replaces all facts for a single `(account, source_type, slice_type, [window_start, window_end))`
/// atomically inside the active transaction so restated days with removed dimensions don't leave ghosts.
pub async fn replace_window_slice_facts(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    source_type: CostSourceType,
    slice_type: CostSliceType,
    window_start: NaiveDate,
    window_end: NaiveDate,
    facts: &[CostDailyFact],
) -> Result<i64, DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "DELETE FROM cost_daily_facts
         WHERE tenant_id = $1
           AND cloud_account_id = $2
           AND source_type = $3
           AND slice_type = $4
           AND usage_date >= $5
           AND usage_date < $6",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(source_type.as_str())
    .bind(slice_type.as_str())
    .bind(window_start)
    .bind(window_end)
    .execute(tx.conn())
    .await?;

    upsert_cost_daily_facts(tx, facts).await
}

/// Queries per-slice totals for a window to power M1 intra-source reconciliation.
pub async fn fetch_slice_window_sums(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    source_type: CostSourceType,
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<Vec<SliceWindowSum>, DbError> {
    let tenant_id = tx.tenant_id();
    let rows = sqlx::query(
        "SELECT slice_type, currency_code,
                SUM(billed_cost) AS billed_sum,
                SUM(effective_cost) AS effective_sum,
                COUNT(*) AS row_count
         FROM cost_daily_facts
         WHERE tenant_id = $1
           AND cloud_account_id = $2
           AND source_type = $3
           AND usage_date >= $4
           AND usage_date < $5
         GROUP BY slice_type, currency_code",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(source_type.as_str())
    .bind(window_start)
    .bind(window_end)
    .fetch_all(tx.conn())
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let slice_str: String = row.try_get("slice_type")?;
        let currency_str: String = row.try_get("currency_code")?;
        out.push(SliceWindowSum {
            slice_type: slice_str.parse()?,
            currency_code: CurrencyCode::new(currency_str)?,
            billed_sum: row.try_get("billed_sum")?,
            effective_sum: row.try_get("effective_sum")?,
            row_count: row.try_get("row_count")?,
        });
    }
    Ok(out)
}

/// Fetches daily time series from a single explicitly selected `slice_type` (never mixes slices!).
#[allow(clippy::too_many_arguments)]
pub async fn query_daily_timeseries(
    tx: &mut TenantTx<'_>,
    source_type: CostSourceType,
    slice_type: CostSliceType,
    start_date: NaiveDate,
    end_date: NaiveDate,
    cloud_account_id: Option<CloudAccountId>,
    sub_account_id: Option<&str>,
    service_name: Option<&str>,
    region_id: Option<&str>,
) -> Result<Vec<DailyPointRow>, DbError> {
    let tenant_id = tx.tenant_id();
    let rows = sqlx::query(
        "SELECT usage_date, currency_code,
                SUM(billed_cost) AS billed_cost,
                SUM(effective_cost) AS effective_cost
         FROM cost_daily_facts
         WHERE tenant_id = $1
           AND source_type = $2
           AND slice_type = $3
           AND usage_date >= $4
           AND usage_date <= $5
           AND ($6::uuid IS NULL OR cloud_account_id = $6)
           AND ($7::text IS NULL OR sub_account_id = $7)
           AND ($8::text IS NULL OR service_name = $8)
           AND ($9::text IS NULL OR region_id = $9)
         GROUP BY usage_date, currency_code
         ORDER BY usage_date ASC, currency_code ASC",
    )
    .bind(tenant_id.0)
    .bind(source_type.as_str())
    .bind(slice_type.as_str())
    .bind(start_date)
    .bind(end_date)
    .bind(cloud_account_id.map(|id| id.0))
    .bind(sub_account_id)
    .bind(service_name)
    .bind(region_id)
    .fetch_all(tx.conn())
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let currency_str: String = row.try_get("currency_code")?;
        out.push(DailyPointRow {
            usage_date: row.try_get("usage_date")?,
            currency_code: CurrencyCode::new(currency_str)?,
            billed_cost: row.try_get("billed_cost")?,
            effective_cost: row.try_get("effective_cost")?,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakdownDimension {
    Service,
    Account,
    Region,
    ChargeCategory,
}

impl BreakdownDimension {
    /// Returns the non-overlapping Cost Explorer slice that owns this dimension.
    pub fn m1_slice(&self) -> CostSliceType {
        match self {
            Self::Service | Self::Account => CostSliceType::AccountService,
            Self::Region => CostSliceType::ServiceRegion,
            Self::ChargeCategory => CostSliceType::ChargeCategory,
        }
    }
}

/// Aggregates spend grouped by one dimension strictly within its owning `slice_type`.
#[allow(clippy::too_many_arguments)]
pub async fn query_dimension_breakdown(
    tx: &mut TenantTx<'_>,
    source_type: CostSourceType,
    dimension: BreakdownDimension,
    start_date: NaiveDate,
    end_date: NaiveDate,
    cloud_account_id: Option<CloudAccountId>,
    sub_account_id: Option<&str>,
    service_name: Option<&str>,
    region_id: Option<&str>,
) -> Result<Vec<DimensionTotalRow>, DbError> {
    let tenant_id = tx.tenant_id();
    let slice_type = dimension.m1_slice();

    let sql: &'static str = match dimension {
        BreakdownDimension::Service => {
            "SELECT service_name AS dimension_key, currency_code,
                    SUM(billed_cost) AS billed_cost,
                    SUM(effective_cost) AS effective_cost
             FROM cost_daily_facts
             WHERE tenant_id = $1
               AND source_type = $2
               AND slice_type = $3
               AND usage_date >= $4
               AND usage_date <= $5
               AND ($6::uuid IS NULL OR cloud_account_id = $6)
               AND ($7::text IS NULL OR sub_account_id = $7)
               AND ($8::text IS NULL OR service_name = $8)
               AND ($9::text IS NULL OR region_id = $9)
             GROUP BY service_name, currency_code
             ORDER BY SUM(effective_cost) DESC, service_name ASC"
        }
        BreakdownDimension::Account => {
            "SELECT sub_account_id AS dimension_key, currency_code,
                    SUM(billed_cost) AS billed_cost,
                    SUM(effective_cost) AS effective_cost
             FROM cost_daily_facts
             WHERE tenant_id = $1
               AND source_type = $2
               AND slice_type = $3
               AND usage_date >= $4
               AND usage_date <= $5
               AND ($6::uuid IS NULL OR cloud_account_id = $6)
               AND ($7::text IS NULL OR sub_account_id = $7)
               AND ($8::text IS NULL OR service_name = $8)
               AND ($9::text IS NULL OR region_id = $9)
             GROUP BY sub_account_id, currency_code
             ORDER BY SUM(effective_cost) DESC, sub_account_id ASC"
        }
        BreakdownDimension::Region => {
            "SELECT region_id AS dimension_key, currency_code,
                    SUM(billed_cost) AS billed_cost,
                    SUM(effective_cost) AS effective_cost
             FROM cost_daily_facts
             WHERE tenant_id = $1
               AND source_type = $2
               AND slice_type = $3
               AND usage_date >= $4
               AND usage_date <= $5
               AND ($6::uuid IS NULL OR cloud_account_id = $6)
               AND ($7::text IS NULL OR sub_account_id = $7)
               AND ($8::text IS NULL OR service_name = $8)
               AND ($9::text IS NULL OR region_id = $9)
             GROUP BY region_id, currency_code
             ORDER BY SUM(effective_cost) DESC, region_id ASC"
        }
        BreakdownDimension::ChargeCategory => {
            "SELECT charge_category AS dimension_key, currency_code,
                    SUM(billed_cost) AS billed_cost,
                    SUM(effective_cost) AS effective_cost
             FROM cost_daily_facts
             WHERE tenant_id = $1
               AND source_type = $2
               AND slice_type = $3
               AND usage_date >= $4
               AND usage_date <= $5
               AND ($6::uuid IS NULL OR cloud_account_id = $6)
               AND ($7::text IS NULL OR sub_account_id = $7)
               AND ($8::text IS NULL OR service_name = $8)
               AND ($9::text IS NULL OR region_id = $9)
             GROUP BY charge_category, currency_code
             ORDER BY SUM(effective_cost) DESC, charge_category ASC"
        }
    };

    let rows = sqlx::query(sql)
        .bind(tenant_id.0)
        .bind(source_type.as_str())
        .bind(slice_type.as_str())
        .bind(start_date)
        .bind(end_date)
        .bind(cloud_account_id.map(|id| id.0))
        .bind(sub_account_id)
        .bind(service_name)
        .bind(region_id)
        .fetch_all(tx.conn())
        .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let currency_str: String = row.try_get("currency_code")?;
        out.push(DimensionTotalRow {
            dimension_key: row.try_get("dimension_key")?,
            currency_code: CurrencyCode::new(currency_str)?,
            billed_cost: row.try_get("billed_cost")?,
            effective_cost: row.try_get("effective_cost")?,
        });
    }
    Ok(out)
}

/// Returns the latest `updated_at` timestamp for explainable `data_as_of` headers.
pub async fn latest_fact_updated_at(
    tx: &mut TenantTx<'_>,
    cloud_account_id: Option<CloudAccountId>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let tenant_id = tx.tenant_id();
    let updated_at: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT MAX(updated_at)
         FROM cost_daily_facts
         WHERE tenant_id = $1
           AND ($2::uuid IS NULL OR cloud_account_id = $2)",
    )
    .bind(tenant_id.0)
    .bind(cloud_account_id.map(|id| id.0))
    .fetch_one(tx.conn())
    .await?;
    Ok(updated_at)
}
