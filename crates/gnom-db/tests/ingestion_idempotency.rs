mod common;

use std::str::FromStr;

use chrono::NaiveDate;
use gnom_core::{
    CloudProvider, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode, IngestionRunKind,
    PermissionTier, SyncStatus,
};
use gnom_db::TenantTx;
use gnom_db::accounts::{NewCloudAccount, insert_cloud_account};
use gnom_db::costs::{fetch_slice_window_sums, replace_window_slice_facts};
use gnom_db::ingestion::{
    get_or_resume_running_run, is_checkpoint_committed, record_checkpoint_committed,
};
use gnom_db::pool::ensure_monthly_partitions;
use gnom_db::tenants::{create_tenant_with_admin, upsert_user};
use rust_decimal::Decimal;
use serde_json::json;

#[tokio::test]
async fn checkpointed_ingestion_and_restatement_replay_are_idempotent() {
    let db = common::setup_test_db().await;

    let user = upsert_user(&db.app_pool, "sub-ing", "ing@gnom.test", "Ing")
        .await
        .expect("user");
    let tenant = create_tenant_with_admin(&db.app_pool, "ing-org", "Ing Org", user.id)
        .await
        .expect("tenant");

    // Verify declarative partition maintenance works under gnom_app.
    let m_start = NaiveDate::from_ymd_opt(2025, 1, 1).expect("d");
    let m_end = NaiveDate::from_ymd_opt(2025, 3, 1).expect("d");
    ensure_monthly_partitions(&db.app_pool, m_start, m_end)
        .await
        .expect("ensure partitions");

    let mut tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
    let acct = insert_cloud_account(
        &mut tx,
        &NewCloudAccount {
            display_name: "Prod AWS".to_owned(),
            external_account_id: "333333333333".to_owned(),
            role_arn: "arn:aws:iam::333333333333:role/gnom-ro".to_owned(),
            external_id: "gnom-ext-333".to_owned(),
            permission_tier: PermissionTier::Tier0BillingRo,
            has_organizations_access: true,
            sync_status: SyncStatus::Syncing,
        },
    )
    .await
    .expect("acct");

    let run_start = NaiveDate::from_ymd_opt(2025, 1, 1).expect("d");
    let run_end = NaiveDate::from_ymd_opt(2025, 3, 1).expect("d");
    let run = get_or_resume_running_run(
        &mut tx,
        acct.id,
        CostSourceType::AwsCostExplorer,
        IngestionRunKind::Backfill,
        run_start,
        run_end,
    )
    .await
    .expect("run");

    let jan_start = NaiveDate::from_ymd_opt(2025, 1, 1).expect("d");
    let feb_start = NaiveDate::from_ymd_opt(2025, 2, 1).expect("d");
    let jan_day = NaiveDate::from_ymd_opt(2025, 1, 15).expect("d");

    // Window 1 (January) commits atomically with checkpoint.
    let jan_facts = vec![
        CostDailyFact {
            tenant_id: tenant.id,
            cloud_account_id: acct.id,
            provider: CloudProvider::Aws,
            source_type: CostSourceType::AwsCostExplorer,
            slice_type: CostSliceType::AccountService,
            usage_date: jan_day,
            sub_account_id: "333333333333".to_owned(),
            service_category: "Compute".to_owned(),
            service_name: "AmazonEC2".to_owned(),
            region_id: String::new(),
            charge_category: String::new(),
            currency_code: CurrencyCode::usd(),
            billed_cost: Decimal::from_str("42.12345678").expect("d"),
            effective_cost: Decimal::from_str("38.00000000").expect("d"),
            list_cost: None,
            usage_quantity: None,
            provider_metadata: json!({}),
            ingestion_run_id: run.id,
        },
        CostDailyFact {
            tenant_id: tenant.id,
            cloud_account_id: acct.id,
            provider: CloudProvider::Aws,
            source_type: CostSourceType::AwsCostExplorer,
            slice_type: CostSliceType::AccountService,
            usage_date: jan_day,
            sub_account_id: "333333333333".to_owned(),
            service_category: "Storage".to_owned(),
            service_name: "AmazonS3".to_owned(),
            region_id: String::new(),
            charge_category: String::new(),
            currency_code: CurrencyCode::usd(),
            billed_cost: Decimal::from_str("10.00000000").expect("d"),
            effective_cost: Decimal::from_str("10.00000000").expect("d"),
            list_cost: None,
            usage_quantity: None,
            provider_metadata: json!({}),
            ingestion_run_id: run.id,
        },
    ];

    replace_window_slice_facts(
        &mut tx,
        acct.id,
        CostSourceType::AwsCostExplorer,
        CostSliceType::AccountService,
        jan_start,
        feb_start,
        &jan_facts,
    )
    .await
    .expect("jan insert");

    record_checkpoint_committed(
        &mut tx,
        run.id,
        acct.id,
        jan_start,
        feb_start,
        CostSliceType::AccountService,
        2,
    )
    .await
    .expect("jan checkpoint");
    tx.commit().await.expect("commit jan");

    // Simulate crash during Window 2 (February): transaction rolls back!
    {
        let mut crashed_tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
        let feb_day = NaiveDate::from_ymd_opt(2025, 2, 10).expect("d");
        replace_window_slice_facts(
            &mut crashed_tx,
            acct.id,
            CostSourceType::AwsCostExplorer,
            CostSliceType::AccountService,
            feb_start,
            run_end,
            &[CostDailyFact {
                tenant_id: tenant.id,
                cloud_account_id: acct.id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type: CostSliceType::AccountService,
                usage_date: feb_day,
                sub_account_id: "333333333333".to_owned(),
                service_category: "Compute".to_owned(),
                service_name: "AmazonEC2".to_owned(),
                region_id: String::new(),
                charge_category: String::new(),
                currency_code: CurrencyCode::usd(),
                billed_cost: Decimal::from_str("99.00").expect("d"),
                effective_cost: Decimal::from_str("99.00").expect("d"),
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id: run.id,
            }],
        )
        .await
        .expect("feb partial write");
        crashed_tx
            .rollback()
            .await
            .expect("simulated crash rollback");
    }

    // Resume run: January checkpoint is committed; February checkpoint is NOT committed.
    let mut resume_tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
    let resumed_run = get_or_resume_running_run(
        &mut resume_tx,
        acct.id,
        CostSourceType::AwsCostExplorer,
        IngestionRunKind::Backfill,
        run_start,
        run_end,
    )
    .await
    .expect("resume");
    assert_eq!(resumed_run.id, run.id);
    assert!(
        is_checkpoint_committed(
            &mut resume_tx,
            run.id,
            jan_start,
            feb_start,
            CostSliceType::AccountService
        )
        .await
        .expect("check jan")
    );
    assert!(
        !is_checkpoint_committed(
            &mut resume_tx,
            run.id,
            feb_start,
            run_end,
            CostSliceType::AccountService
        )
        .await
        .expect("check feb")
    );

    // Replay restated January where S3 was refunded/removed and EC2 was restated to 45.00!
    let restated_jan = vec![CostDailyFact {
        tenant_id: tenant.id,
        cloud_account_id: acct.id,
        provider: CloudProvider::Aws,
        source_type: CostSourceType::AwsCostExplorer,
        slice_type: CostSliceType::AccountService,
        usage_date: jan_day,
        sub_account_id: "333333333333".to_owned(),
        service_category: "Compute".to_owned(),
        service_name: "AmazonEC2".to_owned(),
        region_id: String::new(),
        charge_category: String::new(),
        currency_code: CurrencyCode::usd(),
        billed_cost: Decimal::from_str("45.00000000").expect("d"),
        effective_cost: Decimal::from_str("40.00000000").expect("d"),
        list_cost: None,
        usage_quantity: None,
        provider_metadata: json!({}),
        ingestion_run_id: run.id,
    }];
    replace_window_slice_facts(
        &mut resume_tx,
        acct.id,
        CostSourceType::AwsCostExplorer,
        CostSliceType::AccountService,
        jan_start,
        feb_start,
        &restated_jan,
    )
    .await
    .expect("restate jan");

    let sums = fetch_slice_window_sums(
        &mut resume_tx,
        acct.id,
        CostSourceType::AwsCostExplorer,
        jan_start,
        feb_start,
    )
    .await
    .expect("sums");
    assert_eq!(sums.len(), 1);
    assert_eq!(
        sums[0].row_count, 1,
        "removed S3 row must not remain as ghost"
    );
    assert_eq!(
        sums[0].billed_sum,
        Decimal::from_str("45.00000000").expect("d")
    );
    assert_eq!(
        sums[0].effective_sum,
        Decimal::from_str("40.00000000").expect("d")
    );
    resume_tx.commit().await.expect("commit");
}
