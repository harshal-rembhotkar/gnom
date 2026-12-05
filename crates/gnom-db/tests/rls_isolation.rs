mod common;

use std::str::FromStr;

use chrono::{NaiveDate, Utc};
use gnom_core::{
    CloudProvider, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode, IngestionRunKind,
    PermissionTier, SyncStatus,
};
use gnom_db::TenantTx;
use gnom_db::accounts::{NewCloudAccount, insert_cloud_account};
use gnom_db::audit::record_audit_event;
use gnom_db::costs::upsert_cost_daily_facts;
use gnom_db::idempotency::{SaveIdempotentResponse, save_idempotent_response};
use gnom_db::ingestion::{create_ingestion_run, record_checkpoint_committed};
use gnom_db::jobs::{EnqueueJob, JOB_TYPE_INCREMENTAL_CE, enqueue_job};
use gnom_db::quotas::{API_COST_EXPLORER_GET_COST, consume_daily_api_quota};
use gnom_db::tenants::{create_tenant_with_admin, upsert_user};
use rust_decimal::Decimal;
use serde_json::json;

#[tokio::test]
async fn force_rls_isolates_every_tenant_table_under_gnom_app() {
    let db = common::setup_test_db().await;

    // Create two completely separate tenants & users using gnom_app.
    let user_a = upsert_user(&db.app_pool, "sub-a", "a@acme.test", "Alice")
        .await
        .expect("user A");
    let user_b = upsert_user(&db.app_pool, "sub-b", "b@beta.test", "Bob")
        .await
        .expect("user B");

    let tenant_a = create_tenant_with_admin(&db.app_pool, "acme-a", "Acme A", user_a.id)
        .await
        .expect("tenant A");
    let tenant_b = create_tenant_with_admin(&db.app_pool, "beta-b", "Beta B", user_b.id)
        .await
        .expect("tenant B");

    let usage_date = NaiveDate::from_ymd_opt(2026, 11, 15).expect("date");
    let window_end = NaiveDate::from_ymd_opt(2026, 11, 16).expect("date");

    // Seed data in EVERY tenant-scoped table for both Tenant A and Tenant B.
    for (tenant, user, acct_num, cost_str) in [
        (&tenant_a, &user_a, "111111111111", "125.5000"),
        (&tenant_b, &user_b, "222222222222", "999.9900"),
    ] {
        let mut tx = TenantTx::begin(&db.app_pool, tenant.id)
            .await
            .expect("begin tx");
        let acct = insert_cloud_account(
            &mut tx,
            &NewCloudAccount {
                display_name: format!("AWS {acct_num}"),
                external_account_id: acct_num.to_owned(),
                role_arn: format!("arn:aws:iam::{acct_num}:role/gnom-ro"),
                external_id: format!("gnom-ext-{acct_num}"),
                permission_tier: PermissionTier::Tier0BillingRo,
                has_organizations_access: false,
                sync_status: SyncStatus::Healthy,
            },
        )
        .await
        .expect("insert account");

        let run = create_ingestion_run(
            &mut tx,
            acct.id,
            CostSourceType::AwsCostExplorer,
            IngestionRunKind::Incremental,
            usage_date,
            window_end,
        )
        .await
        .expect("run");

        record_checkpoint_committed(
            &mut tx,
            run.id,
            acct.id,
            usage_date,
            window_end,
            CostSliceType::OrgTotal,
            1,
        )
        .await
        .expect("checkpoint");

        upsert_cost_daily_facts(
            &mut tx,
            &[CostDailyFact {
                tenant_id: tenant.id,
                cloud_account_id: acct.id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type: CostSliceType::OrgTotal,
                usage_date,
                sub_account_id: String::new(),
                service_category: String::new(),
                service_name: String::new(),
                region_id: String::new(),
                charge_category: String::new(),
                currency_code: CurrencyCode::usd(),
                billed_cost: Decimal::from_str(cost_str).expect("dec"),
                effective_cost: Decimal::from_str(cost_str).expect("dec"),
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id: run.id,
            }],
        )
        .await
        .expect("upsert fact");

        enqueue_job(
            &mut tx,
            &EnqueueJob {
                job_type: JOB_TYPE_INCREMENTAL_CE.to_owned(),
                dedupe_key: Some(format!("sync:{}:{}", tenant.id, acct.id)),
                payload: json!({"account_id": acct.id}),
                traceparent: None,
                max_attempts: 3,
                run_after: Utc::now(),
            },
        )
        .await
        .expect("enqueue");

        save_idempotent_response(
            &mut tx,
            &SaveIdempotentResponse {
                key: "idem-1",
                method: "POST",
                path: "/api/v1/accounts",
                request_hash: "hash",
                response_status: 201,
                response_body: &json!({"ok": true}),
                ttl_hours: 24,
            },
        )
        .await
        .expect("idem");

        consume_daily_api_quota(&mut tx, acct.id, API_COST_EXPLORER_GET_COST, 50)
            .await
            .expect("quota");

        record_audit_event(
            &mut tx,
            Some(user.id),
            "account.created",
            "cloud_account",
            Some(&acct.id.to_string()),
            &json!({"tier": "tier0"}),
            Some("req-1"),
        )
        .await
        .expect("audit");

        tx.commit().await.expect("commit");
    }

    // 1. Unset app.current_tenant_id MUST fail closed (return 0 rows everywhere).
    for table in [
        "tenants",
        "tenant_memberships",
        "cloud_accounts",
        "ingestion_runs",
        "ingestion_checkpoints",
        "cost_daily_facts",
        "jobs",
        "idempotency_keys",
        "audit_logs",
        "account_daily_api_usage",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&db.app_pool)
                .await
                .expect("query without tenant setting");
        assert_eq!(count, 0, "table {table} must fail closed when tenant unset");
    }

    // 2. Under Tenant A's TenantTx, raw SELECTs WITHOUT `WHERE tenant_id` must see ONLY Tenant A!
    {
        let mut tx_a = TenantTx::begin(&db.app_pool, tenant_a.id)
            .await
            .expect("tx A");

        let fact_sum: Decimal = sqlx::query_scalar("SELECT SUM(billed_cost) FROM cost_daily_facts")
            .fetch_one(tx_a.conn())
            .await
            .expect("sum under tenant A");
        assert_eq!(fact_sum, Decimal::from_str("125.5000").expect("dec"));

        for table in [
            "tenant_memberships",
            "cloud_accounts",
            "ingestion_runs",
            "ingestion_checkpoints",
            "cost_daily_facts",
            "jobs",
            "idempotency_keys",
            "audit_logs",
            "account_daily_api_usage",
        ] {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(tx_a.conn())
                    .await
                    .expect("count under tenant A");
            assert_eq!(count, 1, "Tenant A must see exactly 1 row in {table}");

            let leaked: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE tenant_id = $1"
            )))
            .bind(tenant_b.id.0)
            .fetch_one(tx_a.conn())
            .await
            .expect("check leak");
            assert_eq!(leaked, 0, "Tenant B rows leaked into Tenant A in {table}");
        }

        // Cross-tenant DELETE attempt must affect 0 rows.
        let del = sqlx::query("DELETE FROM cloud_accounts WHERE tenant_id = $1")
            .bind(tenant_b.id.0)
            .execute(tx_a.conn())
            .await
            .expect("cross-tenant delete");
        assert_eq!(del.rows_affected(), 0);

        // Audit logs must be append-only: UPDATE/DELETE rejected by PostgreSQL permissions.
        let upd_err = sqlx::query("UPDATE audit_logs SET action = 'tampered'")
            .execute(tx_a.conn())
            .await;
        assert!(
            upd_err.is_err(),
            "gnom_app must not be able to UPDATE audit_logs"
        );

        tx_a.rollback().await.expect("rollback");
    }
}
