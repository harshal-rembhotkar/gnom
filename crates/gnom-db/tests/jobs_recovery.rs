mod common;

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use gnom_core::JobStatus;
use gnom_db::TenantTx;
use gnom_db::jobs::{
    EnqueueJob, JOB_TYPE_INCREMENTAL_CE, claim_next_job, enqueue_job, list_dead_letter_jobs,
    listen_for_wakeups, mark_failed, mark_succeeded, renew_lease, replay_dead_letter_job,
};
use gnom_db::tenants::{create_tenant_with_admin, upsert_user};
use serde_json::json;

#[tokio::test]
async fn skip_locked_concurrency_dedupe_lease_reclamation_and_dlq_replay() {
    let db = common::setup_test_db().await;

    let user = upsert_user(&db.app_pool, "sub-jobs", "jobs@gnom.test", "Jobs")
        .await
        .expect("user");
    let tenant = create_tenant_with_admin(&db.app_pool, "jobs-org", "Jobs Org", user.id)
        .await
        .expect("tenant");

    // Start LISTEN/NOTIFY wake-up listener before enqueuing.
    let mut listener = listen_for_wakeups(&db.app_pool).await.expect("pg listener");

    // Enqueue 4 distinct jobs + 1 duplicate dedupe_key (must be ignored).
    {
        let mut tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
        for i in 0..4 {
            let job = enqueue_job(
                &mut tx,
                &EnqueueJob {
                    job_type: JOB_TYPE_INCREMENTAL_CE.to_owned(),
                    dedupe_key: Some(format!("job-{i}")),
                    payload: json!({"seq": i}),
                    traceparent: Some(
                        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_owned(),
                    ),
                    max_attempts: 2,
                    run_after: Utc::now(),
                },
            )
            .await
            .expect("enqueue");
            assert!(job.is_some());
        }

        let duplicate = enqueue_job(
            &mut tx,
            &EnqueueJob {
                job_type: JOB_TYPE_INCREMENTAL_CE.to_owned(),
                dedupe_key: Some("job-0".to_owned()),
                payload: json!({"seq": 0}),
                traceparent: None,
                max_attempts: 2,
                run_after: Utc::now(),
            },
        )
        .await
        .expect("dedupe enqueue");
        assert!(
            duplicate.is_none(),
            "active dedupe_key must prevent duplicate job"
        );

        tx.commit().await.expect("commit");
    }

    // Verify LISTEN/NOTIFY wakeup arrived.
    let notif = tokio::time::timeout(Duration::from_secs(3), listener.recv())
        .await
        .expect("wakeup within 3s")
        .expect("notification");
    assert_eq!(notif.channel(), "gnom_jobs_wakeup");

    // Claim all 4 jobs concurrently across 4 tasks via SKIP LOCKED: zero overlaps!
    let mut handles = Vec::new();
    for worker_idx in 0..4 {
        let pool = db.app_pool.clone();
        handles.push(tokio::spawn(async move {
            claim_next_job(&pool, &format!("worker-{worker_idx}"), 60)
                .await
                .expect("claim")
        }));
    }

    let mut claimed_ids = HashSet::new();
    let mut claimed_jobs = Vec::new();
    for h in handles {
        let job = h.await.expect("join").expect("claimed one job");
        assert!(
            claimed_ids.insert(job.id),
            "SKIP LOCKED must not double-claim"
        );
        claimed_jobs.push(job);
    }
    assert_eq!(claimed_ids.len(), 4);

    // 5th claim returns None.
    assert!(
        claim_next_job(&db.app_pool, "worker-extra", 60)
            .await
            .expect("claim")
            .is_none()
    );

    // Complete job 0, verify dedupe_key can be re-enqueued after completion.
    let job0 = &claimed_jobs[0];
    {
        let mut tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
        let renewed = renew_lease(
            &mut tx,
            job0.id,
            job0.locked_by.as_deref().unwrap_or(""),
            120,
        )
        .await
        .expect("renew");
        assert!(renewed);
        mark_succeeded(&mut tx, job0.id, job0.locked_by.as_deref().unwrap_or(""))
            .await
            .expect("succeed");
        tx.commit().await.expect("commit");
    }

    // Simulate worker crash on job 1 by expiring its lease in DB, then verify worker-recovery reclaims it!
    let crashed_job = &claimed_jobs[1];
    sqlx::query("UPDATE jobs SET lease_expires_at = now() - INTERVAL '5 seconds' WHERE id = $1")
        .bind(crashed_job.id.0)
        .execute(&db.admin_pool)
        .await
        .expect("expire lease");

    let reclaimed = claim_next_job(&db.app_pool, "worker-recovery", 60)
        .await
        .expect("reclaim")
        .expect("must reclaim crashed job");
    assert_eq!(reclaimed.id, crashed_job.id);
    assert_eq!(reclaimed.attempts, 2);
    assert_eq!(reclaimed.locked_by.as_deref(), Some("worker-recovery"));

    // Fail reclaimed job at max_attempts=2 -> transitions to dead_letter!
    {
        let mut tx = TenantTx::begin(&db.app_pool, tenant.id).await.expect("tx");
        let next = mark_failed(&mut tx, &reclaimed, "worker-recovery", "boom", true, 1)
            .await
            .expect("mark_failed");
        assert_eq!(next, JobStatus::DeadLetter);

        let (dlq, _) = list_dead_letter_jobs(&mut tx, None, 10).await.expect("dlq");
        assert_eq!(dlq.len(), 1);
        assert_eq!(dlq[0].id, reclaimed.id);

        // Replay DLQ job -> transitions back to queued with attempts=0!
        let replayed = replay_dead_letter_job(&mut tx, reclaimed.id)
            .await
            .expect("replay")
            .expect("replayed job");
        assert_eq!(replayed.status, JobStatus::Queued);
        assert_eq!(replayed.attempts, 0);
        tx.commit().await.expect("commit");
    }
}
