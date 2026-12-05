use std::collections::HashMap;

use chrono::NaiveDate;
use gnom_core::{CostSliceType, CurrencyCode, ReconciliationResult, ReconciliationStatus};
use gnom_db::costs::SliceWindowSum;
use rust_decimal::Decimal;

/// Default M1 intra-source reconciliation tolerance: `$0.0001`.
pub fn default_m1_tolerance() -> Decimal {
    Decimal::new(1, 4)
}

/// Evaluates M1 intra-source reconciliation across all four required Cost Explorer slices:
/// `OrgTotal`, `AccountService`, `ServiceRegion`, and `ChargeCategory`.
///
/// Safeguard #5: Returns `ReconciliationStatus::Verified` **only** when:
/// 1. All four required slices are present (or all four are cleanly empty for a zero-spend window),
/// 2. All rows share a single ISO 4217 currency code, and
/// 3. Both `billed_cost` and `effective_cost` totals for every grouped slice match `OrgTotal`
///    within `tolerance`.
pub fn verify_ce_window_reconciliation(
    window_start: NaiveDate,
    window_end: NaiveDate,
    sums: &[SliceWindowSum],
    tolerance: Decimal,
) -> ReconciliationResult {
    let mut reasons = Vec::new();

    if sums.is_empty() {
        return ReconciliationResult {
            window_start,
            window_end,
            currency_code: None,
            org_total_billed: None,
            account_service_billed: None,
            service_region_billed: None,
            charge_category_billed: None,
            org_total_effective: None,
            account_service_effective: None,
            service_region_effective: None,
            charge_category_effective: None,
            max_abs_variance: None,
            tolerance,
            status: ReconciliationStatus::Incomplete,
            reasons: vec!["no billing rows found in reconciliation window".to_owned()],
        };
    }

    // Enforce single currency across all slices.
    let mut currency: Option<CurrencyCode> = None;
    let mut mixed_currency = false;
    for s in sums {
        match &currency {
            None => currency = Some(s.currency_code.clone()),
            Some(existing) if existing != &s.currency_code => {
                mixed_currency = true;
                reasons.push(format!(
                    "mixed currencies detected in window: {} vs {}",
                    existing, s.currency_code
                ));
            }
            Some(_) => {}
        }
    }

    let mut by_slice: HashMap<CostSliceType, (Decimal, Decimal)> = HashMap::new();
    for s in sums {
        let entry = by_slice
            .entry(s.slice_type)
            .or_insert((Decimal::ZERO, Decimal::ZERO));
        entry.0 += s.billed_sum;
        entry.1 += s.effective_sum;
    }

    let org = by_slice.get(&CostSliceType::OrgTotal).copied();
    let acct_svc = by_slice.get(&CostSliceType::AccountService).copied();
    let svc_reg = by_slice.get(&CostSliceType::ServiceRegion).copied();
    let charge_cat = by_slice.get(&CostSliceType::ChargeCategory).copied();

    if mixed_currency {
        return ReconciliationResult {
            window_start,
            window_end,
            currency_code: currency,
            org_total_billed: org.map(|v| v.0),
            account_service_billed: acct_svc.map(|v| v.0),
            service_region_billed: svc_reg.map(|v| v.0),
            charge_category_billed: charge_cat.map(|v| v.0),
            org_total_effective: org.map(|v| v.1),
            account_service_effective: acct_svc.map(|v| v.1),
            service_region_effective: svc_reg.map(|v| v.1),
            charge_category_effective: charge_cat.map(|v| v.1),
            max_abs_variance: None,
            tolerance,
            status: ReconciliationStatus::Mismatch,
            reasons,
        };
    }

    for (name, val) in [
        ("org_total", org),
        ("account_service", acct_svc),
        ("service_region", svc_reg),
        ("charge_category", charge_cat),
    ] {
        if val.is_none() {
            reasons.push(format!("missing required slice: {name}"));
        }
    }

    let (Some((org_b, org_e)), Some((as_b, as_e)), Some((sr_b, sr_e)), Some((cc_b, cc_e))) =
        (org, acct_svc, svc_reg, charge_cat)
    else {
        return ReconciliationResult {
            window_start,
            window_end,
            currency_code: currency,
            org_total_billed: org.map(|v| v.0),
            account_service_billed: acct_svc.map(|v| v.0),
            service_region_billed: svc_reg.map(|v| v.0),
            charge_category_billed: charge_cat.map(|v| v.0),
            org_total_effective: org.map(|v| v.1),
            account_service_effective: acct_svc.map(|v| v.1),
            service_region_effective: svc_reg.map(|v| v.1),
            charge_category_effective: charge_cat.map(|v| v.1),
            max_abs_variance: None,
            tolerance,
            status: ReconciliationStatus::Incomplete,
            reasons,
        };
    };

    let diffs = [
        ("account_service.billed", (as_b - org_b).abs()),
        ("account_service.effective", (as_e - org_e).abs()),
        ("service_region.billed", (sr_b - org_b).abs()),
        ("service_region.effective", (sr_e - org_e).abs()),
        ("charge_category.billed", (cc_b - org_b).abs()),
        ("charge_category.effective", (cc_e - org_e).abs()),
    ];

    let mut max_var = Decimal::ZERO;
    for (label, diff) in diffs {
        if diff > max_var {
            max_var = diff;
        }
        if diff > tolerance {
            reasons.push(format!(
                "{label} variance {diff} exceeds tolerance {tolerance}"
            ));
        }
    }

    let status = if reasons.is_empty() {
        ReconciliationStatus::Verified
    } else {
        ReconciliationStatus::Mismatch
    };

    ReconciliationResult {
        window_start,
        window_end,
        currency_code: currency,
        org_total_billed: Some(org_b),
        account_service_billed: Some(as_b),
        service_region_billed: Some(sr_b),
        charge_category_billed: Some(cc_b),
        org_total_effective: Some(org_e),
        account_service_effective: Some(as_e),
        service_region_effective: Some(sr_e),
        charge_category_effective: Some(cc_e),
        max_abs_variance: Some(max_var),
        tolerance,
        status,
        reasons,
    }
}
