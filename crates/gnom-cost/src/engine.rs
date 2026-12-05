use chrono::{Datelike, NaiveDate};
use gnom_core::{CostBasis, CostSourceType, CurrencyCode, DomainError};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PeriodDelta {
    #[schema(value_type = String)]
    pub current_total: Decimal,
    #[schema(value_type = String)]
    pub prior_total: Decimal,
    #[schema(value_type = String)]
    pub abs_delta: Decimal,
    /// `None` when `prior_total == 0` to avoid misleading infinite percentages.
    #[schema(value_type = Option<String>)]
    pub pct_delta: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ForecastEstimate {
    #[schema(value_type = String)]
    pub daily_run_rate: Decimal,
    #[schema(value_type = String)]
    pub forecasted_month_total: Decimal,
    pub elapsed_days: u32,
    pub days_in_month: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BreakdownItem {
    pub key: String,
    #[schema(value_type = String)]
    pub amount: Decimal,
    /// Percentage share of total spend (`0.00` to `100.00`), rounded to 2 decimal places.
    #[schema(value_type = Option<String>)]
    pub share_pct: Option<Decimal>,
}

/// Ensures every row shares a single currency; refuses to silently combine mixed currencies.
pub fn enforce_single_currency<'a>(
    currencies: impl IntoIterator<Item = &'a CurrencyCode>,
) -> Result<Option<CurrencyCode>, DomainError> {
    let mut seen: Option<CurrencyCode> = None;
    for c in currencies {
        match &seen {
            None => seen = Some(c.clone()),
            Some(existing) if existing != c => {
                return Err(DomainError::CurrencyMismatch {
                    left: existing.as_str().to_owned(),
                    right: c.as_str().to_owned(),
                });
            }
            Some(_) => {}
        }
    }
    Ok(seen)
}

/// Computes exact absolute and percentage delta between current and prior periods.
pub fn compute_delta(
    current_total: Decimal,
    prior_total: Decimal,
) -> Result<PeriodDelta, DomainError> {
    let abs_delta = current_total
        .checked_sub(prior_total)
        .ok_or_else(|| DomainError::Internal("decimal overflow computing delta".to_owned()))?;

    let pct_delta = if prior_total.is_zero() {
        None
    } else {
        let ratio = abs_delta
            .checked_div(prior_total.abs())
            .ok_or_else(|| DomainError::Internal("decimal division error".to_owned()))?;
        let pct = ratio
            .checked_mul(Decimal::from(100))
            .ok_or_else(|| DomainError::Internal("decimal multiplication overflow".to_owned()))?;
        Some(pct.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero))
    };

    Ok(PeriodDelta {
        current_total,
        prior_total,
        abs_delta,
        pct_delta,
    })
}

/// Returns the number of calendar days in the month of `date` (handles leap years accurately).
pub fn days_in_month(year: i32, month: u32) -> Result<u32, DomainError> {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1)
        .ok_or_else(|| DomainError::validation("invalid year/month"))?;
    let next_first = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .ok_or_else(|| DomainError::validation("invalid next year/month"))?;
    let days = (next_first - first).num_days();
    u32::try_from(days).map_err(|_| DomainError::Internal("invalid day count".to_owned()))
}

/// Computes deterministic linear End-Of-Month forecast from Month-To-Date spend.
pub fn compute_linear_eom_forecast(
    mtd_total: Decimal,
    as_of_date: NaiveDate,
) -> Result<ForecastEstimate, DomainError> {
    let total_days = days_in_month(as_of_date.year(), as_of_date.month())?;
    let elapsed_days = as_of_date.day().max(1);

    let elapsed_dec = Decimal::from(elapsed_days);
    let total_dec = Decimal::from(total_days);

    let daily_run_rate = mtd_total
        .checked_div(elapsed_dec)
        .ok_or_else(|| DomainError::Internal("decimal division error".to_owned()))?;
    let forecasted = daily_run_rate
        .checked_mul(total_dec)
        .ok_or_else(|| DomainError::Internal("decimal overflow in forecast".to_owned()))?;

    Ok(ForecastEstimate {
        daily_run_rate: daily_run_rate
            .round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero),
        forecasted_month_total: forecasted
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero),
        elapsed_days,
        days_in_month: total_days,
    })
}

/// Computes deterministic share percentages for breakdown items.
pub fn compute_breakdown_shares(
    items: &[(String, Decimal)],
) -> Result<Vec<BreakdownItem>, DomainError> {
    let mut total = Decimal::ZERO;
    for (_, amt) in items {
        total = total.checked_add(*amt).ok_or_else(|| {
            DomainError::Internal("decimal overflow summing breakdown".to_owned())
        })?;
    }

    let mut out = Vec::with_capacity(items.len());
    for (key, amt) in items {
        let share_pct = if total.is_zero() {
            None
        } else {
            let pct = amt
                .checked_div(total)
                .and_then(|r| r.checked_mul(Decimal::from(100)))
                .ok_or_else(|| {
                    DomainError::Internal("decimal share calculation error".to_owned())
                })?;
            Some(pct.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero))
        };
        out.push(BreakdownItem {
            key: key.clone(),
            amount: *amt,
            share_pct,
        });
    }
    Ok(out)
}

/// Renders deterministic RFC 4180 CSV with explicit financial metadata columns.
pub fn render_breakdown_csv(
    dimension_name: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
    cost_basis: CostBasis,
    currency: &CurrencyCode,
    source_type: CostSourceType,
    items: &[BreakdownItem],
) -> String {
    let mut out = String::from(
        "start_date,end_date,dimension,dimension_value,cost_basis,currency_code,amount,share_pct,source_type\n",
    );
    for item in items {
        let share = item.share_pct.map(|p| p.to_string()).unwrap_or_default();
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{}\n",
            start_date,
            end_date,
            csv_escape(dimension_name),
            csv_escape(&item.key),
            cost_basis.as_str(),
            currency.as_str(),
            item.amount,
            share,
            source_type.as_str(),
        ));
    }
    out
}

fn csv_escape(input: &str) -> String {
    if input.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", input.replace('"', "\"\""))
    } else {
        input.to_owned()
    }
}
