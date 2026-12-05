use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{NaiveDate, Utc};
use gnom_cli::worker::{WorkerContext, process_claimed_job};
use gnom_core::traits::{AccountVerifier, BillingSource, BoxFuture};
use gnom_core::{
    CloudAccount, CloudProvider, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode,
    DomainError, IngestionRunId, IngestionRunStatus, JobStatus, LinkedAccount,
    PermissionProbeResult, PermissionTier, ReconciliationStatus, SyncStatus,
};
use gnom_db::accounts::{NewCloudAccount, get_cloud_account, insert_cloud_account};
use gnom_db::ingestion::list_ingestion_runs;
use gnom_db::jobs::{
    EnqueueJob, JOB_TYPE_BACKFILL_CE, claim_next_job, enqueue_job, list_dead_letter_jobs,
};
use gnom_db::tenants::{create_tenant_with_admin, upsert_user};
use gnom_db::{PoolConfig, TenantTx, connect_pool, run_migrations};
use postgresql_embedded::{PostgreSQL, Settings, VersionReq};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::OnceCell;
use url::Url;
use uuid::Uuid;

struct EmbeddedServerGuard {
    admin_url: String,
    _embedded: Option<PostgreSQL>,
}

static SHARED_PG: OnceCell<Arc<EmbeddedServerGuard>> = OnceCell::const_new();

async fn shared_server() -> Arc<EmbeddedServerGuard> {
    SHARED_PG
        .get_or_init(|| async {
            if let Ok(admin_url) = std::env::var("GNOM_TEST_ADMIN_DATABASE_URL") {
                return Arc::new(EmbeddedServerGuard {
                    admin_url,
                    _embedded: None,
                });
            }

            let cache_dir =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-embedded-cache");
            let data_dir = std::env::temp_dir().join(format!("gnom-worker-pg-{}", Uuid::new_v4()));

            let mut settings = Settings {
                version: VersionReq::parse("=17.4.0").expect("valid pg version"),
                installation_dir: cache_dir.clone(),
                data_dir,
                temporary: true,
                ..Settings::default()
            };
            settings.password = "postgres".to_owned();

            let mut pg = PostgreSQL::new(settings);
            if let Err(err) = pg.setup().await {
                let compat_link = cache_dir.join("17.4.0/lib/libxml2.so.2");
                let system_libxml = PathBuf::from("/usr/lib/x86_64-linux-gnu/libxml2.so.16");
                if err.to_string().contains("libxml2.so.2")
                    && !compat_link.exists()
                    && system_libxml.exists()
                {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&system_libxml, &compat_link);
                    pg.setup().await.expect("setup pg after libxml2 compat");
                } else {
                    panic!("setup embedded pg: {err:?}");
                }
            }
            pg.start().await.expect("start embedded pg");

            let admin_url = pg.settings().url("postgres");
            Arc::new(EmbeddedServerGuard {
                admin_url,
                _embedded: Some(pg),
            })
        })
        .await
        .clone()
}

fn replace_db_and_creds(base_url: &str, db_name: &str, user: Option<(&str, &str)>) -> String {
    let mut parsed = Url::parse(base_url).expect("valid postgres url");
    parsed.set_path(&format!("/{db_name}"));
    if let Some((u, p)) = user {
        parsed.set_username(u).expect("set user");
        parsed.set_password(Some(p)).expect("set password");
    }
    parsed.to_string()
}

async fn setup_app_pool() -> PgPool {
    let server = shared_server().await;
    let db_name = format!("gnom_worker_test_{}", Uuid::new_v4().simple());

    let root = connect_pool(&server.admin_url, &PoolConfig::default())
        .await
        .expect("root connect");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&root)
        .await
        .expect("create test db");
    root.close().await;

    let admin_url = replace_db_and_creds(&server.admin_url, &db_name, None);
    let admin = connect_pool(&admin_url, &PoolConfig::default())
        .await
        .expect("admin connect");
    run_migrations(&admin).await.expect("run migrations");
    admin.close().await;

    let app_url = replace_db_and_creds(
        &server.admin_url,
        &db_name,
        Some(("gnom_app", "gnom_app_dev_password")),
    );
    connect_pool(&app_url, &PoolConfig::default())
        .await
        .expect("connect as gnom_app")
}

struct NoopVerifier;

impl AccountVerifier for NoopVerifier {
    fn verify_connection<'a>(
        &'a self,
        _role_arn: &'a str,
        _external_id: &'a str,
    ) -> BoxFuture<'a, Result<PermissionProbeResult, DomainError>> {
        Box::pin(async {
            Ok(PermissionProbeResult {
                caller_arn: "arn:aws:sts::111222333444:assumed-role/gnom-ro/s".to_owned(),
                aws_account_id: "111222333444".to_owned(),
                has_cost_explorer: true,
                has_organizations: false,
                warnings: Vec::new(),
            })
        })
    }

    fn discover_linked_accounts<'a>(
        &'a self,
        _account: &'a CloudAccount,
    ) -> BoxFuture<'a, Result<Vec<LinkedAccount>, DomainError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Fails once with retryable `AwsThrottled` on `ServiceRegion` to verify checkpoint resume,
/// and counts total fetch calls to prove already-committed slices are never re-fetched.
struct FaultInjectingBillingSource {
    calls: Arc<AtomicUsize>,
    fail_service_region_once: Arc<AtomicUsize>,
    force_auth_error: bool,
}

impl BillingSource for FaultInjectingBillingSource {
    fn fetch_daily_slice<'a>(
        &'a self,
        account: &'a CloudAccount,
        ingestion_run_id: IngestionRunId,
        window_start: NaiveDate,
        _window_end: NaiveDate,
        slice_type: CostSliceType,
        quota_guard: &'a mut (dyn FnMut() -> BoxFuture<'a, Result<(), DomainError>> + Send),
    ) -> BoxFuture<'a, Result<Vec<CostDailyFact>, DomainError>> {
        let calls = self.calls.clone();
        let fail_once = self.fail_service_region_once.clone();
        let force_auth = self.force_auth_error;
        let tenant_id = account.tenant_id;
        let account_id = account.id;
        Box::pin(async move {
            quota_guard().await?;
            calls.fetch_add(1, Ordering::SeqCst);

            if force_auth {
                return Err(DomainError::AwsAuthFailed(
                    "AccessDenied: role revoked".to_owned(),
                ));
            }

            if slice_type == CostSliceType::ServiceRegion
                && fail_once.fetch_sub(1, Ordering::SeqCst) > 0
            {
                return Err(DomainError::AwsThrottled(
                    "ThrottlingException: Rate exceeded".to_owned(),
                ));
            }

            let (sub_account_id, service_name, region_id, charge_category) = match slice_type {
                CostSliceType::OrgTotal => {
                    (String::new(), String::new(), String::new(), String::new())
                }
                CostSliceType::AccountService => (
                    "111222333444".to_owned(),
                    "Amazon EC2".to_owned(),
                    String::new(),
                    String::new(),
                ),
                CostSliceType::ServiceRegion => (
                    String::new(),
                    "Amazon EC2".to_owned(),
                    "us-east-1".to_owned(),
                    String::new(),
                ),
                CostSliceType::ChargeCategory => (
                    String::new(),
                    String::new(),
                    String::new(),
                    "Usage".to_owned(),
                ),
                CostSliceType::FullLineItem => unreachable!(),
            };

            Ok(vec![CostDailyFact {
                tenant_id,
                cloud_account_id: account_id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type,
                usage_date: window_start,
                sub_account_id,
                service_category: "Compute".to_owned(),
                service_name,
                region_id,
                charge_category,
                currency_code: CurrencyCode::usd(),
                billed_cost: Decimal::new(4250, 2),
                effective_cost: Decimal::new(3900, 2),
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id,
            }])
        })
    }
}

#[tokio::test]
async fn worker_resumes_checkpoints_verifies_reconciliation_and_classifies_auth_error() {
    let pool = setup_app_pool().await;
    let user = upsert_user(
        &pool,
        "sub-worker-test",
        "worker@gnom.local",
        "Worker Tester",
    )
    .await
    .expect("user");
    let tenant = create_tenant_with_admin(&pool, "worker-org", "Worker Org", user.id)
        .await
        .expect("tenant");

    let account = {
        let mut tx = TenantTx::begin(&pool, tenant.id).await.expect("tx");
        let acc = insert_cloud_account(
            &mut tx,
            &NewCloudAccount {
                display_name: "Sandbox".to_owned(),
                external_account_id: "111222333444".to_owned(),
                role_arn: "arn:aws:iam::111222333444:role/gnom-ro".to_owned(),
                external_id: "gnom-ext-1234567890abcdef1234567890abcdef".to_owned(),
                permission_tier: PermissionTier::Tier0BillingRo,
                has_organizations_access: false,
                sync_status: SyncStatus::Pending,
            },
        )
        .await
        .expect("account");
        enqueue_job(
            &mut tx,
            &EnqueueJob {
                job_type: JOB_TYPE_BACKFILL_CE.to_owned(),
                dedupe_key: Some(format!("backfill:{}", acc.id)),
                payload: json!({ "cloud_account_id": acc.id.0, "months": 1 }),
                traceparent: None,
                max_attempts: 5,
                run_after: Utc::now(),
            },
        )
        .await
        .expect("enqueue");
        tx.commit().await.expect("commit");
        acc
    };

    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let ctx = WorkerContext {
        db_pool: pool.clone(),
        billing_source: Arc::new(FaultInjectingBillingSource {
            calls: fetch_calls.clone(),
            fail_service_region_once: Arc::new(AtomicUsize::new(1)),
            force_auth_error: false,
        }),
        account_verifier: Arc::new(NoopVerifier),
        worker_id: "worker-test-1".to_owned(),
        lease_seconds: 60,
        daily_ce_quota_per_account: 200,
    };

    // Attempt 1: hits throttling on slice 3 (ServiceRegion) after committing slices 1 & 2.
    let job1 = claim_next_job(&pool, &ctx.worker_id, 60)
        .await
        .expect("claim 1")
        .expect("job 1");
    process_claimed_job(&ctx, &job1).await.expect("process 1");
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 3);

    // Move run_after to now so we can claim attempt 2 immediately without sleeping.
    {
        let mut tx = TenantTx::begin(&pool, tenant.id).await.expect("tx");
        sqlx::query("UPDATE jobs SET run_after = now() - INTERVAL '1 second' WHERE tenant_id = $1 AND id = $2")
            .bind(tenant.id.0)
            .bind(job1.id.0)
            .execute(tx.conn())
            .await
            .expect("fast-forward retry");
        tx.commit().await.expect("commit");
    }

    // Attempt 2: skips the 2 committed checkpoints and fetches ONLY ServiceRegion + ChargeCategory (+2 calls = 5 total).
    let job2 = claim_next_job(&pool, &ctx.worker_id, 60)
        .await
        .expect("claim 2")
        .expect("job 2");
    assert_eq!(job2.id, job1.id);
    assert_eq!(job2.attempts, 2);
    process_claimed_job(&ctx, &job2).await.expect("process 2");
    assert_eq!(
        fetch_calls.load(Ordering::SeqCst),
        5,
        "already-committed checkpoints must not be re-fetched on retry"
    );

    // Verify ingestion run is Completed + ReconciliationStatus::Verified and account is Healthy.
    {
        let mut tx = TenantTx::begin(&pool, tenant.id).await.expect("tx");
        let (runs, _) = list_ingestion_runs(&mut tx, account.id, None, 10)
            .await
            .expect("runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, IngestionRunStatus::Completed);
        assert_eq!(
            runs[0].reconciliation_status,
            ReconciliationStatus::Verified
        );

        let updated_acc = get_cloud_account(&mut tx, account.id)
            .await
            .expect("get acc")
            .expect("acc");
        assert_eq!(updated_acc.sync_status, SyncStatus::Healthy);
        assert!(updated_acc.last_synced_at.is_some());
        tx.commit().await.expect("commit");
    }

    // Now test non-retryable AwsAuthFailed -> immediately dead-letters job & sets sync_status = AuthError.
    let auth_job = {
        let mut tx = TenantTx::begin(&pool, tenant.id).await.expect("tx");
        let j = enqueue_job(
            &mut tx,
            &EnqueueJob {
                job_type: JOB_TYPE_BACKFILL_CE.to_owned(),
                dedupe_key: None,
                payload: json!({ "cloud_account_id": account.id.0, "months": 1 }),
                traceparent: None,
                max_attempts: 5,
                run_after: Utc::now(),
            },
        )
        .await
        .expect("enqueue auth fail")
        .expect("job");
        tx.commit().await.expect("commit");
        j
    };

    let auth_fail_ctx = WorkerContext {
        db_pool: pool.clone(),
        billing_source: Arc::new(FaultInjectingBillingSource {
            calls: Arc::new(AtomicUsize::new(0)),
            fail_service_region_once: Arc::new(AtomicUsize::new(0)),
            force_auth_error: true,
        }),
        account_verifier: Arc::new(NoopVerifier),
        worker_id: "worker-test-auth".to_owned(),
        lease_seconds: 60,
        daily_ce_quota_per_account: 200,
    };

    let claimed = claim_next_job(&pool, &auth_fail_ctx.worker_id, 60)
        .await
        .expect("claim auth fail")
        .expect("job");
    assert_eq!(claimed.id, auth_job.id);
    process_claimed_job(&auth_fail_ctx, &claimed)
        .await
        .expect("process auth fail");

    let mut tx = TenantTx::begin(&pool, tenant.id).await.expect("tx");
    let updated_acc = get_cloud_account(&mut tx, account.id)
        .await
        .expect("get acc")
        .expect("acc");
    assert_eq!(updated_acc.sync_status, SyncStatus::AuthError);
    let (dlq, _) = list_dead_letter_jobs(&mut tx, None, 10).await.expect("dlq");
    assert_eq!(dlq.len(), 1);
    assert_eq!(dlq[0].id, auth_job.id);
    assert_eq!(dlq[0].status, JobStatus::DeadLetter);
    tx.commit().await.expect("commit");
}
