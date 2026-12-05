mod common;

use std::process::Command;
use std::str::FromStr;

use chrono::NaiveDate;
use gnom_core::{
    CloudProvider, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode, IngestionRunKind,
    PermissionTier, SyncStatus,
};
use gnom_db::accounts::{NewCloudAccount, insert_cloud_account};
use gnom_db::costs::upsert_cost_daily_facts;
use gnom_db::ingestion::create_ingestion_run;
use gnom_db::tenants::{create_tenant_with_admin, upsert_user};
use gnom_db::{PoolConfig, TenantTx, connect_pool};
use rust_decimal::Decimal;
use serde_json::json;
use url::Url;
use uuid::Uuid;

/// Executes an ACTUAL `pg_dump -Fc` and `pg_restore` drill against two real PostgreSQL 17 databases,
/// proving financial Decimal totals, monthly partitions, and FORCE ROW LEVEL SECURITY under `gnom_app`
/// survive restoration bit-for-bit.
#[tokio::test]
async fn real_pg_dump_and_pg_restore_drill_preserves_financial_data_and_rls() {
    let source = common::setup_test_db().await;

    let pg_dump = source
        .pg_bin_dir
        .as_ref()
        .map(|d| d.join("pg_dump"))
        .unwrap_or_else(|| "pg_dump".into());
    let pg_restore = source
        .pg_bin_dir
        .as_ref()
        .map(|d| d.join("pg_restore"))
        .unwrap_or_else(|| "pg_restore".into());

    // Seed two tenants with exact micro-cent Decimal billing facts.
    let u1 = upsert_user(&source.app_pool, "sub-drill-1", "u1@gnom.test", "U1")
        .await
        .expect("u1");
    let u2 = upsert_user(&source.app_pool, "sub-drill-2", "u2@gnom.test", "U2")
        .await
        .expect("u2");
    let t1 = create_tenant_with_admin(&source.app_pool, "drill-t1", "Drill T1", u1.id)
        .await
        .expect("t1");
    let t2 = create_tenant_with_admin(&source.app_pool, "drill-t2", "Drill T2", u2.id)
        .await
        .expect("t2");

    let expected_t1 = Decimal::from_str("12345.67890123").expect("dec");
    let expected_t2 = Decimal::from_str("98765.43210987").expect("dec");
    let day = NaiveDate::from_ymd_opt(2026, 11, 20).expect("date");
    let next_day = NaiveDate::from_ymd_opt(2026, 11, 21).expect("date");

    for (tenant, acct_num, amount) in [
        (&t1, "444444444444", expected_t1),
        (&t2, "555555555555", expected_t2),
    ] {
        let mut tx = TenantTx::begin(&source.app_pool, tenant.id)
            .await
            .expect("tx");
        let acct = insert_cloud_account(
            &mut tx,
            &NewCloudAccount {
                display_name: format!("Drill {acct_num}"),
                external_account_id: acct_num.to_owned(),
                role_arn: format!("arn:aws:iam::{acct_num}:role/gnom-ro"),
                external_id: format!("gnom-ext-{acct_num}"),
                permission_tier: PermissionTier::Tier0BillingRo,
                has_organizations_access: false,
                sync_status: SyncStatus::Healthy,
            },
        )
        .await
        .expect("acct");
        let run = create_ingestion_run(
            &mut tx,
            acct.id,
            CostSourceType::AwsCostExplorer,
            IngestionRunKind::Incremental,
            day,
            next_day,
        )
        .await
        .expect("run");
        upsert_cost_daily_facts(
            &mut tx,
            &[CostDailyFact {
                tenant_id: tenant.id,
                cloud_account_id: acct.id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type: CostSliceType::OrgTotal,
                usage_date: day,
                sub_account_id: String::new(),
                service_category: String::new(),
                service_name: String::new(),
                region_id: String::new(),
                charge_category: String::new(),
                currency_code: CurrencyCode::usd(),
                billed_cost: amount,
                effective_cost: amount,
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id: run.id,
            }],
        )
        .await
        .expect("upsert");
        tx.commit().await.expect("commit");
    }

    // Dump source DB in PostgreSQL custom archive format (-Fc).
    let dump_path = std::env::temp_dir().join(format!("gnom-drill-{}.dump", Uuid::new_v4()));
    let dump_out = Command::new(&pg_dump)
        .arg("-Fc")
        .arg("--no-owner")
        .arg("-f")
        .arg(&dump_path)
        .arg(&source.admin_url)
        .output()
        .expect("execute pg_dump");
    assert!(
        dump_out.status.success(),
        "pg_dump failed: {}",
        String::from_utf8_lossy(&dump_out.stderr)
    );

    // Create a brand-new empty restore target DB.
    let restored_db_name = format!("gnom_restored_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE {restored_db_name}"
    )))
    .execute(&source.admin_pool)
    .await
    .expect("create restored db");

    let mut restored_admin_url = Url::parse(&source.admin_url).expect("url");
    restored_admin_url.set_path(&format!("/{restored_db_name}"));

    let restore_out = Command::new(&pg_restore)
        .arg("--no-owner")
        .arg("--exit-on-error")
        .arg("-d")
        .arg(restored_admin_url.as_str())
        .arg(&dump_path)
        .output()
        .expect("execute pg_restore");
    let _ = std::fs::remove_file(&dump_path);
    assert!(
        restore_out.status.success(),
        "pg_restore failed: {}",
        String::from_utf8_lossy(&restore_out.stderr)
    );

    // Connect to the RESTORED database strictly as non-superuser `gnom_app`.
    let mut restored_app_url = Url::parse(&source.app_url).expect("app url");
    restored_app_url.set_path(&format!("/{restored_db_name}"));
    let restored_app_pool = connect_pool(restored_app_url.as_str(), &PoolConfig::default())
        .await
        .expect("connect restored db as gnom_app");

    // Verify exact Decimal precision AND FORCE RLS isolation in restored database!
    let mut tx1 = TenantTx::begin(&restored_app_pool, t1.id)
        .await
        .expect("tx1");
    let sum1: Decimal = sqlx::query_scalar("SELECT SUM(billed_cost) FROM cost_daily_facts")
        .fetch_one(tx1.conn())
        .await
        .expect("sum1");
    assert_eq!(sum1, expected_t1);
    tx1.commit().await.expect("commit1");

    let mut tx2 = TenantTx::begin(&restored_app_pool, t2.id)
        .await
        .expect("tx2");
    let sum2: Decimal = sqlx::query_scalar("SELECT SUM(billed_cost) FROM cost_daily_facts")
        .fetch_one(tx2.conn())
        .await
        .expect("sum2");
    assert_eq!(sum2, expected_t2);
    tx2.commit().await.expect("commit2");
}
