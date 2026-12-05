use std::str::FromStr;

use chrono::NaiveDate;
use gnom_core::{
    CostBasis, CostSliceType, CostSourceType, CurrencyCode, DomainError, ReconciliationStatus,
};
use gnom_cost::{
    compute_breakdown_shares, compute_delta, compute_linear_eom_forecast, default_m1_tolerance,
    enforce_single_currency, render_breakdown_csv, verify_ce_window_reconciliation,
};
use gnom_db::costs::SliceWindowSum;
use rust_decimal::Decimal;

#[test]
fn golden_microcent_summation_and_credits_remain_exact() {
    // 100,000 invocations at $0.00000033 + EC2 compute + negative AWS credit.
    let mut total = Decimal::ZERO;
    let unit = Decimal::from_str("0.00000033").expect("d");
    for _ in 0..1000 {
        total += unit;
    }
    assert_eq!(total, Decimal::from_str("0.00033000").expect("d"));

    let items = vec![
        (
            "AmazonEC2".to_owned(),
            Decimal::from_str("1250.4500").expect("d"),
        ),
        (
            "AmazonS3".to_owned(),
            Decimal::from_str("249.5500").expect("d"),
        ),
        (
            "Credit".to_owned(),
            Decimal::from_str("-100.0000").expect("d"),
        ),
    ];
    let breakdown = compute_breakdown_shares(&items).expect("shares");
    // Net total = 1400.0000
    assert_eq!(
        breakdown[0].share_pct,
        Some(Decimal::from_str("89.32").expect("d"))
    );
    assert_eq!(
        breakdown[1].share_pct,
        Some(Decimal::from_str("17.83").expect("d"))
    );
    assert_eq!(
        breakdown[2].share_pct,
        Some(Decimal::from_str("-7.14").expect("d"))
    );
}

#[test]
fn golden_deltas_and_zero_prior_period() {
    let delta = compute_delta(
        Decimal::from_str("1500.00").expect("d"),
        Decimal::from_str("1200.00").expect("d"),
    )
    .expect("delta");
    assert_eq!(delta.abs_delta, Decimal::from_str("300.00").expect("d"));
    assert_eq!(
        delta.pct_delta,
        Some(Decimal::from_str("25.00").expect("d"))
    );

    let zero_prior =
        compute_delta(Decimal::from_str("50.00").expect("d"), Decimal::ZERO).expect("zero prior");
    assert_eq!(zero_prior.abs_delta, Decimal::from_str("50.00").expect("d"));
    assert_eq!(zero_prior.pct_delta, None);
}

#[test]
fn golden_leap_year_and_standard_eom_forecasts() {
    // 2024 is a leap year (29 days in Feb). $1,000 over 10 days -> $100/day -> $2,900.00.
    let leap = compute_linear_eom_forecast(
        Decimal::from_str("1000.00").expect("d"),
        NaiveDate::from_ymd_opt(2024, 2, 10).expect("d"),
    )
    .expect("leap");
    assert_eq!(leap.days_in_month, 29);
    assert_eq!(leap.elapsed_days, 10);
    assert_eq!(
        leap.daily_run_rate,
        Decimal::from_str("100.0000").expect("d")
    );
    assert_eq!(
        leap.forecasted_month_total,
        Decimal::from_str("2900.00").expect("d")
    );

    // 2026 is non-leap (28 days in Feb). $1,000 over 10 days -> $2,800.00.
    let non_leap = compute_linear_eom_forecast(
        Decimal::from_str("1000.00").expect("d"),
        NaiveDate::from_ymd_opt(2026, 2, 10).expect("d"),
    )
    .expect("non-leap");
    assert_eq!(non_leap.days_in_month, 28);
    assert_eq!(
        non_leap.forecasted_month_total,
        Decimal::from_str("2800.00").expect("d")
    );
}

#[test]
fn enforces_single_currency_strictly() {
    let usd = CurrencyCode::usd();
    let eur = CurrencyCode::new("EUR").expect("eur");
    assert_eq!(
        enforce_single_currency([&usd, &usd]).expect("ok"),
        Some(usd.clone())
    );
    let err = enforce_single_currency([&usd, &eur]).expect_err("must reject mixed");
    assert!(matches!(err, DomainError::CurrencyMismatch { .. }));
}

#[test]
fn reconciliation_only_verifies_when_all_four_slices_match_within_tolerance() {
    let start = NaiveDate::from_ymd_opt(2026, 11, 1).expect("d");
    let end = NaiveDate::from_ymd_opt(2026, 12, 1).expect("d");
    let tol = default_m1_tolerance();

    let verified_sums = vec![
        SliceWindowSum {
            slice_type: CostSliceType::OrgTotal,
            currency_code: CurrencyCode::usd(),
            billed_sum: Decimal::from_str("1000.000000").expect("d"),
            effective_sum: Decimal::from_str("920.500000").expect("d"),
            row_count: 30,
        },
        SliceWindowSum {
            slice_type: CostSliceType::AccountService,
            currency_code: CurrencyCode::usd(),
            billed_sum: Decimal::from_str("1000.000050").expect("d"),
            effective_sum: Decimal::from_str("920.500000").expect("d"),
            row_count: 120,
        },
        SliceWindowSum {
            slice_type: CostSliceType::ServiceRegion,
            currency_code: CurrencyCode::usd(),
            billed_sum: Decimal::from_str("1000.000000").expect("d"),
            effective_sum: Decimal::from_str("920.499950").expect("d"),
            row_count: 90,
        },
        SliceWindowSum {
            slice_type: CostSliceType::ChargeCategory,
            currency_code: CurrencyCode::usd(),
            billed_sum: Decimal::from_str("1000.000000").expect("d"),
            effective_sum: Decimal::from_str("920.500000").expect("d"),
            row_count: 40,
        },
    ];
    let ok_res = verify_ce_window_reconciliation(start, end, &verified_sums, tol);
    assert_eq!(ok_res.status, ReconciliationStatus::Verified);
    assert!(ok_res.reasons.is_empty());

    // Missing ChargeCategory slice -> MUST be Incomplete (never Verified!).
    let incomplete = verify_ce_window_reconciliation(start, end, &verified_sums[..3], tol);
    assert_eq!(incomplete.status, ReconciliationStatus::Incomplete);

    // Drift exceeding $0.0001 -> MUST be Mismatch!
    let mut drifted = verified_sums.clone();
    drifted[1].billed_sum = Decimal::from_str("1005.000000").expect("d");
    let mismatch = verify_ce_window_reconciliation(start, end, &drifted, tol);
    assert_eq!(mismatch.status, ReconciliationStatus::Mismatch);
    assert_eq!(
        mismatch.max_abs_variance,
        Some(Decimal::from_str("5.000000").expect("d"))
    );

    // Mixed currency -> MUST be Mismatch!
    let mut mixed = verified_sums;
    mixed[2].currency_code = CurrencyCode::new("EUR").expect("eur");
    let mixed_res = verify_ce_window_reconciliation(start, end, &mixed, tol);
    assert_eq!(mixed_res.status, ReconciliationStatus::Mismatch);
}

#[test]
fn deterministic_csv_escapes_commas_and_quotes() {
    let items = compute_breakdown_shares(&[
        (
            "Amazon EC2, Compute".to_owned(),
            Decimal::from_str("75.00").expect("d"),
        ),
        (
            "Amazon S3".to_owned(),
            Decimal::from_str("25.00").expect("d"),
        ),
    ])
    .expect("shares");
    let csv = render_breakdown_csv(
        "service",
        NaiveDate::from_ymd_opt(2026, 11, 1).expect("d"),
        NaiveDate::from_ymd_opt(2026, 11, 30).expect("d"),
        CostBasis::Amortized,
        &CurrencyCode::usd(),
        CostSourceType::AwsCostExplorer,
        &items,
    );
    assert!(csv.contains("\"Amazon EC2, Compute\",amortized,USD,75.00,75.00,aws_cost_explorer"));
}
