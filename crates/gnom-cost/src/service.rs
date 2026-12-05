use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use gnom_core::{
    CloudAccountId, CostBasis, CostSliceType, CostSourceType, CurrencyCode, DomainError,
    ReconciliationStatus, TenantId,
};
use gnom_db::TenantTx;
use gnom_db::costs::{
    BreakdownDimension, DailyPointRow, DimensionTotalRow, latest_fact_updated_at,
    query_daily_timeseries, query_dimension_breakdown,
};
use gnom_db::ingestion::latest_reconciliation_status;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::engine::{
    BreakdownItem, ForecastEstimate, PeriodDelta, compute_breakdown_shares, compute_delta,
    compute_linear_eom_forecast, enforce_single_currency, render_breakdown_csv,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DailyCostPoint {
    pub date: NaiveDate,
    #[schema(value_type = String)]
    pub amount: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CostSummaryResponse {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub cost_basis: CostBasis,
    pub currency_code: Option<CurrencyCode>,
    pub source_type: CostSourceType,
    pub data_as_of: Option<DateTime<Utc>>,
    pub reconciliation_status: ReconciliationStatus,
    #[schema(value_type = String)]
    pub total_spend: Decimal,
    pub period_delta: PeriodDelta,
    pub mtd_forecast: Option<ForecastEstimate>,
    pub top_services: Vec<BreakdownItem>,
    pub top_accounts: Vec<BreakdownItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CostTimeseriesResponse {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub cost_basis: CostBasis,
    pub currency_code: Option<CurrencyCode>,
    pub source_type: CostSourceType,
    pub slice_type: CostSliceType,
    pub data_as_of: Option<DateTime<Utc>>,
    pub reconciliation_status: ReconciliationStatus,
    pub points: Vec<DailyCostPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CostBreakdownResponse {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub group_by: String,
    pub cost_basis: CostBasis,
    pub currency_code: Option<CurrencyCode>,
    pub source_type: CostSourceType,
    pub slice_type: CostSliceType,
    pub data_as_of: Option<DateTime<Utc>>,
    pub reconciliation_status: ReconciliationStatus,
    #[schema(value_type = String)]
    pub total_spend: Decimal,
    pub items: Vec<BreakdownItem>,
    pub next_cursor: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct CostFilter {
    pub cloud_account_id: Option<CloudAccountId>,
    pub sub_account_id: Option<String>,
    pub service_name: Option<String>,
    pub region_id: Option<String>,
}

/// Deterministic, RLS-enforced financial query service.
#[derive(Clone)]
pub struct CostService {
    pool: PgPool,
}

type CurrencyDimensionTotals = (Option<CurrencyCode>, Vec<(String, Decimal)>);

impl CostService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    fn select_cost(
        basis: CostBasis,
        billed: Decimal,
        effective: Decimal,
    ) -> Result<Decimal, DomainError> {
        match basis {
            CostBasis::Unblended => Ok(billed),
            CostBasis::Amortized => Ok(effective),
            CostBasis::NetAmortized | CostBasis::List => Err(DomainError::validation(
                "net_amortized and list cost bases require Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
            )),
        }
    }

    /// Validates M1 Cost Explorer 2-dimension filter constraints cleanly instead of returning misleading totals.
    fn select_timeseries_slice(filter: &CostFilter) -> Result<CostSliceType, DomainError> {
        match (
            filter.sub_account_id.as_deref(),
            filter.service_name.as_deref(),
            filter.region_id.as_deref(),
        ) {
            (Some(_), _, Some(_)) => Err(DomainError::validation(
                "combining sub_account_id and region_id filters simultaneously requires Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
            )),
            (Some(_), _, None) => Ok(CostSliceType::AccountService),
            (None, _, Some(_)) => Ok(CostSliceType::ServiceRegion),
            (None, Some(_), None) => Ok(CostSliceType::AccountService),
            (None, None, None) => Ok(CostSliceType::OrgTotal),
        }
    }

    fn validate_breakdown_filters(
        dimension: BreakdownDimension,
        filter: &CostFilter,
    ) -> Result<(), DomainError> {
        match dimension {
            BreakdownDimension::Service | BreakdownDimension::Account => {
                if filter.region_id.is_some() {
                    return Err(DomainError::validation(
                        "filtering account/service breakdown by region_id requires Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
                    ));
                }
            }
            BreakdownDimension::Region => {
                if filter.sub_account_id.is_some() {
                    return Err(DomainError::validation(
                        "filtering region breakdown by sub_account_id requires Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
                    ));
                }
            }
            BreakdownDimension::ChargeCategory => {
                if filter.sub_account_id.is_some()
                    || filter.service_name.is_some()
                    || filter.region_id.is_some()
                {
                    return Err(DomainError::validation(
                        "filtering charge_category breakdown by account/service/region requires Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
                    ));
                }
            }
        }
        Ok(())
    }

    fn sum_daily_rows(
        rows: &[DailyPointRow],
        basis: CostBasis,
    ) -> Result<(Option<CurrencyCode>, Decimal), DomainError> {
        let currency = enforce_single_currency(rows.iter().map(|r| &r.currency_code))?;
        let mut total = Decimal::ZERO;
        for row in rows {
            let amt = Self::select_cost(basis, row.billed_cost, row.effective_cost)?;
            total = total.checked_add(amt).ok_or_else(|| {
                DomainError::Internal("decimal overflow summing daily rows".to_owned())
            })?;
        }
        Ok((currency, total))
    }

    fn collect_dimension_items(
        rows: &[DimensionTotalRow],
        basis: CostBasis,
    ) -> Result<CurrencyDimensionTotals, DomainError> {
        let currency = enforce_single_currency(rows.iter().map(|r| &r.currency_code))?;
        let mut pairs = Vec::with_capacity(rows.len());
        for row in rows {
            let amt = Self::select_cost(basis, row.billed_cost, row.effective_cost)?;
            pairs.push((row.dimension_key.clone(), amt));
        }
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok((currency, pairs))
    }

    pub async fn get_summary(
        &self,
        tenant_id: TenantId,
        start_date: NaiveDate,
        end_date: NaiveDate,
        cost_basis: CostBasis,
        cloud_account_id: Option<CloudAccountId>,
    ) -> Result<CostSummaryResponse, DomainError> {
        if end_date < start_date {
            return Err(DomainError::validation("end_date must be >= start_date"));
        }
        let span_days = (end_date - start_date).num_days() + 1;
        let prior_end = start_date - Duration::days(1);
        let prior_start = prior_end - Duration::days(span_days - 1);

        let mut tx = TenantTx::begin(&self.pool, tenant_id).await?;
        let source = CostSourceType::AwsCostExplorer;

        let current_rows = query_daily_timeseries(
            &mut tx,
            source,
            CostSliceType::OrgTotal,
            start_date,
            end_date,
            cloud_account_id,
            None,
            None,
            None,
        )
        .await?;
        let prior_rows = query_daily_timeseries(
            &mut tx,
            source,
            CostSliceType::OrgTotal,
            prior_start,
            prior_end,
            cloud_account_id,
            None,
            None,
            None,
        )
        .await?;

        let (cur_curr, current_total) = Self::sum_daily_rows(&current_rows, cost_basis)?;
        let (prior_curr, prior_total) = Self::sum_daily_rows(&prior_rows, cost_basis)?;
        let currency_code = enforce_single_currency(cur_curr.iter().chain(prior_curr.iter()))?;
        let period_delta = compute_delta(current_total, prior_total)?;

        let svc_rows = query_dimension_breakdown(
            &mut tx,
            source,
            BreakdownDimension::Service,
            start_date,
            end_date,
            cloud_account_id,
            None,
            None,
            None,
        )
        .await?;
        let (_, svc_pairs) = Self::collect_dimension_items(&svc_rows, cost_basis)?;
        let top_services = compute_breakdown_shares(&svc_pairs)?
            .into_iter()
            .take(5)
            .collect();

        let acct_rows = query_dimension_breakdown(
            &mut tx,
            source,
            BreakdownDimension::Account,
            start_date,
            end_date,
            cloud_account_id,
            None,
            None,
            None,
        )
        .await?;
        let (_, acct_pairs) = Self::collect_dimension_items(&acct_rows, cost_basis)?;
        let top_accounts = compute_breakdown_shares(&acct_pairs)?
            .into_iter()
            .take(5)
            .collect();

        let data_as_of = latest_fact_updated_at(&mut tx, cloud_account_id).await?;
        let reconciliation_status = latest_reconciliation_status(&mut tx, cloud_account_id).await?;
        tx.commit().await?;

        // Compute linear EOM forecast when viewing an active/single month starting on day 1.
        let mtd_forecast = if start_date.day() == 1
            && start_date.year() == end_date.year()
            && start_date.month() == end_date.month()
        {
            Some(compute_linear_eom_forecast(current_total, end_date)?)
        } else {
            None
        };

        Ok(CostSummaryResponse {
            start_date,
            end_date,
            cost_basis,
            currency_code,
            source_type: source,
            data_as_of,
            reconciliation_status,
            total_spend: current_total,
            period_delta,
            mtd_forecast,
            top_services,
            top_accounts,
        })
    }

    pub async fn get_timeseries(
        &self,
        tenant_id: TenantId,
        start_date: NaiveDate,
        end_date: NaiveDate,
        cost_basis: CostBasis,
        filter: &CostFilter,
    ) -> Result<CostTimeseriesResponse, DomainError> {
        if end_date < start_date {
            return Err(DomainError::validation("end_date must be >= start_date"));
        }
        let slice_type = Self::select_timeseries_slice(filter)?;
        let source = CostSourceType::AwsCostExplorer;

        let mut tx = TenantTx::begin(&self.pool, tenant_id).await?;
        let rows = query_daily_timeseries(
            &mut tx,
            source,
            slice_type,
            start_date,
            end_date,
            filter.cloud_account_id,
            filter.sub_account_id.as_deref(),
            filter.service_name.as_deref(),
            filter.region_id.as_deref(),
        )
        .await?;
        let data_as_of = latest_fact_updated_at(&mut tx, filter.cloud_account_id).await?;
        let reconciliation_status =
            latest_reconciliation_status(&mut tx, filter.cloud_account_id).await?;
        tx.commit().await?;

        let currency_code = enforce_single_currency(rows.iter().map(|r| &r.currency_code))?;
        let mut points = Vec::with_capacity(rows.len());
        for row in rows {
            points.push(DailyCostPoint {
                date: row.usage_date,
                amount: Self::select_cost(cost_basis, row.billed_cost, row.effective_cost)?,
            });
        }

        Ok(CostTimeseriesResponse {
            start_date,
            end_date,
            cost_basis,
            currency_code,
            source_type: source,
            slice_type,
            data_as_of,
            reconciliation_status,
            points,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_breakdown(
        &self,
        tenant_id: TenantId,
        dimension: BreakdownDimension,
        start_date: NaiveDate,
        end_date: NaiveDate,
        cost_basis: CostBasis,
        filter: &CostFilter,
        cursor: Option<usize>,
        limit: usize,
    ) -> Result<CostBreakdownResponse, DomainError> {
        if end_date < start_date {
            return Err(DomainError::validation("end_date must be >= start_date"));
        }
        Self::validate_breakdown_filters(dimension, filter)?;
        let source = CostSourceType::AwsCostExplorer;

        let mut tx = TenantTx::begin(&self.pool, tenant_id).await?;
        let rows = query_dimension_breakdown(
            &mut tx,
            source,
            dimension,
            start_date,
            end_date,
            filter.cloud_account_id,
            filter.sub_account_id.as_deref(),
            filter.service_name.as_deref(),
            filter.region_id.as_deref(),
        )
        .await?;
        let data_as_of = latest_fact_updated_at(&mut tx, filter.cloud_account_id).await?;
        let reconciliation_status =
            latest_reconciliation_status(&mut tx, filter.cloud_account_id).await?;
        tx.commit().await?;

        let (currency_code, pairs) = Self::collect_dimension_items(&rows, cost_basis)?;
        let all_items = compute_breakdown_shares(&pairs)?;
        let mut total_spend = Decimal::ZERO;
        for item in &all_items {
            total_spend = total_spend
                .checked_add(item.amount)
                .ok_or_else(|| DomainError::Internal("decimal overflow".to_owned()))?;
        }

        let offset = cursor.unwrap_or(0);
        let page_size = limit.clamp(1, 100);
        let slice: Vec<BreakdownItem> = all_items
            .iter()
            .skip(offset)
            .take(page_size)
            .cloned()
            .collect();
        let next_cursor = if offset + slice.len() < all_items.len() {
            Some(offset + slice.len())
        } else {
            None
        };

        let group_by = match dimension {
            BreakdownDimension::Service => "service",
            BreakdownDimension::Account => "account",
            BreakdownDimension::Region => "region",
            BreakdownDimension::ChargeCategory => "charge_category",
        }
        .to_owned();

        Ok(CostBreakdownResponse {
            start_date,
            end_date,
            group_by,
            cost_basis,
            currency_code,
            source_type: source,
            slice_type: dimension.m1_slice(),
            data_as_of,
            reconciliation_status,
            total_spend,
            items: slice,
            next_cursor,
        })
    }

    pub async fn export_breakdown_csv(
        &self,
        tenant_id: TenantId,
        dimension: BreakdownDimension,
        start_date: NaiveDate,
        end_date: NaiveDate,
        cost_basis: CostBasis,
        filter: &CostFilter,
    ) -> Result<String, DomainError> {
        let resp = self
            .get_breakdown(
                tenant_id, dimension, start_date, end_date, cost_basis, filter, None, 100,
            )
            .await?;
        let currency = resp.currency_code.unwrap_or_else(CurrencyCode::usd);
        Ok(render_breakdown_csv(
            &resp.group_by,
            start_date,
            end_date,
            cost_basis,
            &currency,
            resp.source_type,
            &resp.items,
        ))
    }
}
