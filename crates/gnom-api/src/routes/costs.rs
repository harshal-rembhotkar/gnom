use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, NaiveDate, Utc};
use gnom_core::{CloudAccountId, CostBasis};
use gnom_cost::{CostBreakdownResponse, CostFilter, CostSummaryResponse, CostTimeseriesResponse};
use gnom_db::costs::BreakdownDimension;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::state::AppState;

fn default_date_range() -> (NaiveDate, NaiveDate) {
    let today = Utc::now().date_naive();
    let start = today - Duration::days(29);
    (start, today)
}

fn parse_dimension(raw: Option<&str>) -> Result<BreakdownDimension, ApiError> {
    match raw.unwrap_or("service") {
        "service" => Ok(BreakdownDimension::Service),
        "account" => Ok(BreakdownDimension::Account),
        "region" => Ok(BreakdownDimension::Region),
        "charge_category" => Ok(BreakdownDimension::ChargeCategory),
        other => Err(ApiError::validation(
            format!(
                "invalid group_by '{other}'; expected one of service, account, region, charge_category"
            ),
            Vec::new(),
        )),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct SummaryQuery {
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub cost_basis: Option<CostBasis>,
    pub cloud_account_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct TimeseriesQuery {
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub cost_basis: Option<CostBasis>,
    pub cloud_account_id: Option<Uuid>,
    pub sub_account_id: Option<String>,
    pub service_name: Option<String>,
    pub region_id: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct BreakdownQuery {
    pub group_by: Option<String>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub cost_basis: Option<CostBasis>,
    pub cloud_account_id: Option<Uuid>,
    pub sub_account_id: Option<String>,
    pub service_name: Option<String>,
    pub region_id: Option<String>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
}

#[utoipa::path(
    get,
    path = "/api/v1/costs/summary",
    tag = "Costs",
    security(("bearer_auth" = [])),
    params(SummaryQuery),
    responses(
        (status = 200, description = "Deterministic spend summary with period delta, forecast, top services/accounts, and reconciliation badge", body = CostSummaryResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation error", body = crate::error::ProblemDetails),
    )
)]
pub async fn get_summary_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(q): Query<SummaryQuery>,
) -> Result<Json<CostSummaryResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "read cost summary")?;
    let (def_start, def_end) = default_date_range();
    let start_date = q.start_date.unwrap_or(def_start);
    let end_date = q.end_date.unwrap_or(def_end);
    let basis = q.cost_basis.unwrap_or(CostBasis::Unblended);

    let resp = state
        .cost_service
        .get_summary(
            auth.tenant_id,
            start_date,
            end_date,
            basis,
            q.cloud_account_id.map(CloudAccountId),
        )
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok(Json(resp))
}

#[utoipa::path(
    get,
    path = "/api/v1/costs/timeseries",
    tag = "Costs",
    security(("bearer_auth" = [])),
    params(TimeseriesQuery),
    responses(
        (status = 200, description = "Daily cost timeseries using Decimal precision", body = CostTimeseriesResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation or unsupported M1 3-way filter error", body = crate::error::ProblemDetails),
    )
)]
pub async fn get_timeseries_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(q): Query<TimeseriesQuery>,
) -> Result<Json<CostTimeseriesResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "read cost timeseries")?;
    let (def_start, def_end) = default_date_range();
    let start_date = q.start_date.unwrap_or(def_start);
    let end_date = q.end_date.unwrap_or(def_end);
    let basis = q.cost_basis.unwrap_or(CostBasis::Unblended);
    let filter = CostFilter {
        cloud_account_id: q.cloud_account_id.map(CloudAccountId),
        sub_account_id: q.sub_account_id.filter(|s| !s.trim().is_empty()),
        service_name: q.service_name.filter(|s| !s.trim().is_empty()),
        region_id: q.region_id.filter(|s| !s.trim().is_empty()),
    };

    let resp = state
        .cost_service
        .get_timeseries(auth.tenant_id, start_date, end_date, basis, &filter)
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok(Json(resp))
}

#[utoipa::path(
    get,
    path = "/api/v1/costs/breakdown",
    tag = "Costs",
    security(("bearer_auth" = [])),
    params(BreakdownQuery),
    responses(
        (status = 200, description = "Paginated cost breakdown by service, account, region, or charge_category", body = CostBreakdownResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation or unsupported M1 3-way filter error", body = crate::error::ProblemDetails),
    )
)]
pub async fn get_breakdown_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(q): Query<BreakdownQuery>,
) -> Result<Json<CostBreakdownResponse>, ApiError> {
    auth.require(auth.role.can_read_costs(), "read cost breakdown")?;
    let dimension = parse_dimension(q.group_by.as_deref())
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?;
    let (def_start, def_end) = default_date_range();
    let start_date = q.start_date.unwrap_or(def_start);
    let end_date = q.end_date.unwrap_or(def_end);
    let basis = q.cost_basis.unwrap_or(CostBasis::Unblended);
    let filter = CostFilter {
        cloud_account_id: q.cloud_account_id.map(CloudAccountId),
        sub_account_id: q.sub_account_id.filter(|s| !s.trim().is_empty()),
        service_name: q.service_name.filter(|s| !s.trim().is_empty()),
        region_id: q.region_id.filter(|s| !s.trim().is_empty()),
    };

    let resp = state
        .cost_service
        .get_breakdown(
            auth.tenant_id,
            dimension,
            start_date,
            end_date,
            basis,
            &filter,
            q.cursor,
            q.limit.unwrap_or(50),
        )
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    Ok(Json(resp))
}

#[utoipa::path(
    get,
    path = "/api/v1/costs/export.csv",
    tag = "Costs",
    security(("bearer_auth" = [])),
    params(BreakdownQuery),
    responses(
        (status = 200, description = "CSV breakdown export with Decimal-formatted values", content_type = "text/csv", body = String),
        (status = 401, description = "Unauthorized", body = crate::error::ProblemDetails),
        (status = 422, description = "Validation error", body = crate::error::ProblemDetails),
    )
)]
pub async fn export_costs_csv_handler(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Query(q): Query<BreakdownQuery>,
) -> Result<Response, ApiError> {
    auth.require(auth.role.can_read_costs(), "export cost CSV")?;
    let dimension = parse_dimension(q.group_by.as_deref())
        .map_err(|e| e.with_request_id(auth.request_id.clone()))?;
    let (def_start, def_end) = default_date_range();
    let start_date = q.start_date.unwrap_or(def_start);
    let end_date = q.end_date.unwrap_or(def_end);
    let basis = q.cost_basis.unwrap_or(CostBasis::Unblended);
    let filter = CostFilter {
        cloud_account_id: q.cloud_account_id.map(CloudAccountId),
        sub_account_id: q.sub_account_id.filter(|s| !s.trim().is_empty()),
        service_name: q.service_name.filter(|s| !s.trim().is_empty()),
        region_id: q.region_id.filter(|s| !s.trim().is_empty()),
    };

    let csv = state
        .cost_service
        .export_breakdown_csv(
            auth.tenant_id,
            dimension,
            start_date,
            end_date,
            basis,
            &filter,
        )
        .await
        .map_err(|e| ApiError::from(e).with_request_id(auth.request_id.clone()))?;

    let filename = format!("gnom-costs-{start_date}-to-{end_date}.csv");
    let disposition = format!("attachment; filename=\"{filename}\"");
    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (CONTENT_DISPOSITION, disposition),
        ],
        csv,
    )
        .into_response())
}
