use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, NaiveDate, Utc};
use gnom_core::traits::{AccountVerifier, BillingSource};
use gnom_core::{
    CloudAccountId, CostSliceType, CostSourceType, DomainError, IngestionRunKind, JobRecord,
    ReconciliationResult, ReconciliationStatus, SyncStatus,
};
use gnom_cost::{default_m1_tolerance, verify_ce_window_reconciliation};
use gnom_db::TenantTx;
use gnom_db::accounts::{
    get_cloud_account, list_active_accounts_for_scheduler, update_sync_status,
    upsert_linked_accounts,
};
use gnom_db::costs::{fetch_slice_window_sums, replace_window_slice_facts};
use gnom_db::ingestion::{
    complete_ingestion_run, fail_ingestion_run, get_or_resume_running_run, is_checkpoint_committed,
    record_checkpoint_committed,
};
use gnom_db::jobs::{
    EnqueueJob, JOB_TYPE_BACKFILL_CE, JOB_TYPE_ENSURE_PARTITIONS, JOB_TYPE_INCREMENTAL_CE,
    claim_next_job, enqueue_job, listen_for_wakeups, mark_failed, mark_succeeded, renew_lease,
};
use gnom_db::pool::ensure_monthly_partitions;
use gnom_db::quotas::{API_COST_EXPLORER_GET_COST, consume_daily_api_quota};
use rand::RngExt;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone)]
pub struct WorkerContext {
    pub db_pool: PgPool,
    pub billing_source: Arc<dyn BillingSource>,
    pub account_verifier: Arc<dyn AccountVerifier>,
    pub worker_id: String,
    pub lease_seconds: i32,
    pub daily_ce_quota_per_account: i32,
}

/// Computes `months` consecutive monthly `[window_start, window_end)` intervals ending at `as_of` (exclusive).
pub fn monthly_backfill_windows(as_of: NaiveDate, months: u32) -> Vec<(NaiveDate, NaiveDate)> {
    let months = months.clamp(1, 14);
    let mut windows = Vec::with_capacity(months as usize);

    let mut cur_start = NaiveDate::from_ymd_opt(as_of.year(), as_of.month(), 1).unwrap_or(as_of);

    // Walk backward `months - 1` calendar months.
    for _ in 1..months {
        cur_start = prev_month_start(cur_start);
    }

    for _ in 0..months {
        let next = next_month_start(cur_start);
        let end = if next > as_of { as_of } else { next };
        if cur_start < end {
            windows.push((cur_start, end));
        }
        cur_start = next;
    }

    windows
}

fn prev_month_start(first_of_month: NaiveDate) -> NaiveDate {
    let (y, m) = if first_of_month.month() == 1 {
        (first_of_month.year() - 1, 12)
    } else {
        (first_of_month.year(), first_of_month.month() - 1)
    };
    NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(first_of_month)
}

fn next_month_start(first_of_month: NaiveDate) -> NaiveDate {
    let (y, m) = if first_of_month.month() == 12 {
        (first_of_month.year() + 1, 1)
    } else {
        (first_of_month.year(), first_of_month.month() + 1)
    };
    NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(first_of_month)
}

/// Computes rolling incremental Cost Explorer windows:
/// - Rolling 5-day settlement window `[today - 5, today)`
/// - During days 1–10 of a new month, also re-syncs the entire prior calendar month for invoice finalization.
pub fn incremental_windows(today: NaiveDate) -> Vec<(NaiveDate, NaiveDate)> {
    let mut windows = Vec::new();
    if today.day() <= 10 {
        let this_month = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
        let prev_month = prev_month_start(this_month);
        windows.push((prev_month, this_month));
    }
    let start = today - chrono::Duration::days(5);
    if start < today {
        windows.push((start, today));
    }
    windows
}

fn is_retryable_error(err: &DomainError) -> bool {
    matches!(
        err,
        DomainError::AwsThrottled(_)
            | DomainError::ExternalService(_)
            | DomainError::RateLimited(_)
            | DomainError::Internal(_)
    )
}

fn compute_backoff_seconds(attempts: i32) -> i64 {
    let exp = (attempts.saturating_sub(1)).clamp(0, 8) as u32;
    let base = 5_i64.saturating_mul(1_i64 << exp).min(900);
    let jitter: i64 = rand::rng().random_range(0..=5);
    base + jitter
}

/// Processes a single claimed job with periodic lease renewal heartbeat and structured error handling.
pub async fn process_claimed_job(ctx: &WorkerContext, job: &JobRecord) -> Result<(), DomainError> {
    let started = Instant::now();
    let job_type = job.job_type.clone();
    let tenant_id = job.tenant_id;
    let job_id = job.id;
    let worker_id = ctx.worker_id.clone();

    // Background lease heartbeat task extending lease every `lease_seconds / 2`.
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let hb_pool = ctx.db_pool.clone();
    let hb_worker = worker_id.clone();
    let lease_secs = ctx.lease_seconds;
    let heartbeat = tokio::spawn(async move {
        let interval = Duration::from_secs(((lease_secs / 2).max(5)) as u64);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(interval) => {
                    if let Ok(mut tx) = TenantTx::begin(&hb_pool, tenant_id).await {
                        let _ = renew_lease(&mut tx, job_id, &hb_worker, lease_secs).await;
                        let _ = tx.commit().await;
                    }
                }
                _ = stop_rx.changed() => break,
            }
        }
    });

    let outcome = match job.job_type.as_str() {
        JOB_TYPE_BACKFILL_CE => run_ce_sync_job(ctx, job, IngestionRunKind::Backfill).await,
        JOB_TYPE_INCREMENTAL_CE => run_ce_sync_job(ctx, job, IngestionRunKind::Incremental).await,
        JOB_TYPE_ENSURE_PARTITIONS => run_ensure_partitions_job(ctx).await,
        other => Err(DomainError::validation(format!(
            "unknown job_type: {other}"
        ))),
    };

    let _ = stop_tx.send(true);
    let _ = heartbeat.await;

    let elapsed = started.elapsed().as_secs_f64();
    metrics::histogram!("gnom_job_duration_seconds", "job_type" => job_type.clone())
        .record(elapsed);

    let mut tx = TenantTx::begin(&ctx.db_pool, tenant_id).await?;
    match outcome {
        Ok(()) => {
            mark_succeeded(&mut tx, job_id, &worker_id).await?;
            tx.commit().await?;
            metrics::counter!("gnom_jobs_succeeded_total", "job_type" => job_type).increment(1);
            Ok(())
        }
        Err(err) => {
            let retryable = is_retryable_error(&err);
            let backoff = compute_backoff_seconds(job.attempts);
            let msg = err.to_string();
            let next_status =
                mark_failed(&mut tx, job, &worker_id, &msg, retryable, backoff).await?;
            tx.commit().await?;
            tracing::warn!(
                job_id = %job_id,
                tenant_id = %tenant_id,
                job_type = %job_type,
                retryable = retryable,
                next_status = next_status.as_str(),
                error = %msg,
                "job execution failed"
            );
            Ok(())
        }
    }
}

async fn run_ensure_partitions_job(ctx: &WorkerContext) -> Result<(), DomainError> {
    let today = Utc::now().date_naive();
    let start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    let mut end = start;
    for _ in 0..4 {
        end = next_month_start(end);
    }
    let created = ensure_monthly_partitions(&ctx.db_pool, start, end).await?;
    tracing::info!(
        created_partitions = created,
        "ensured monthly cost_daily_facts partitions"
    );
    Ok(())
}

async fn run_ce_sync_job(
    ctx: &WorkerContext,
    job: &JobRecord,
    run_kind: IngestionRunKind,
) -> Result<(), DomainError> {
    let account_uuid = job
        .payload
        .get("cloud_account_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| DomainError::validation("job payload missing valid cloud_account_id"))?;
    let account_id = CloudAccountId(account_uuid);

    let today = Utc::now().date_naive();
    let windows = match run_kind {
        IngestionRunKind::Backfill => {
            let months = job
                .payload
                .get("months")
                .and_then(|v| v.as_u64())
                .unwrap_or(12) as u32;
            monthly_backfill_windows(today, months)
        }
        IngestionRunKind::Incremental | IngestionRunKind::Restatement => incremental_windows(today),
    };

    if windows.is_empty() {
        return Ok(());
    }

    let overall_start = windows.first().map(|w| w.0).unwrap_or(today);
    let overall_end = windows.last().map(|w| w.1).unwrap_or(today);

    // Ensure partitions exist for the full ingestion range before writing facts.
    ensure_monthly_partitions(&ctx.db_pool, overall_start, overall_end).await?;

    // Load account and resume/create the ingestion run inside TenantTx.
    let (account, run) = {
        let mut tx = TenantTx::begin(&ctx.db_pool, job.tenant_id).await?;
        let account = get_cloud_account(&mut tx, account_id)
            .await?
            .ok_or_else(|| {
                DomainError::NotFound(format!("cloud account {account_id} not found"))
            })?;
        update_sync_status(&mut tx, account_id, SyncStatus::Syncing, None, false).await?;
        let run = get_or_resume_running_run(
            &mut tx,
            account_id,
            CostSourceType::AwsCostExplorer,
            run_kind,
            overall_start,
            overall_end,
        )
        .await?;
        tx.commit().await?;
        (account, run)
    };

    // Refresh linked accounts best-effort outside DB transaction.
    if let Ok(linked) = ctx
        .account_verifier
        .discover_linked_accounts(&account)
        .await
        && !linked.is_empty()
        && let Ok(mut tx) = TenantTx::begin(&ctx.db_pool, job.tenant_id).await
    {
        let _ = upsert_linked_accounts(&mut tx, account_id, &linked).await;
        let _ = tx.commit().await;
    }

    let mut total_rows_written: i64 = 0;
    let mut window_reconciliations: Vec<ReconciliationResult> = Vec::with_capacity(windows.len());
    let tolerance = default_m1_tolerance();

    const M1_SLICES: [CostSliceType; 4] = [
        CostSliceType::OrgTotal,
        CostSliceType::AccountService,
        CostSliceType::ServiceRegion,
        CostSliceType::ChargeCategory,
    ];

    for (win_start, win_end) in &windows {
        for slice in M1_SLICES {
            // Skip committed checkpoints on crash recovery.
            let already_committed = {
                let mut tx = TenantTx::begin(&ctx.db_pool, job.tenant_id).await?;
                let done =
                    is_checkpoint_committed(&mut tx, run.id, *win_start, *win_end, slice).await?;
                tx.commit().await?;
                done
            };
            if already_committed {
                continue;
            }

            let pool_for_quota = ctx.db_pool.clone();
            let tenant_for_quota = job.tenant_id;
            let daily_limit = ctx.daily_ce_quota_per_account;
            let mut quota_guard = move || {
                let pool = pool_for_quota.clone();
                Box::pin(async move {
                    let mut tx = TenantTx::begin(&pool, tenant_for_quota).await?;
                    consume_daily_api_quota(
                        &mut tx,
                        account_id,
                        API_COST_EXPLORER_GET_COST,
                        daily_limit,
                    )
                    .await?;
                    tx.commit().await?;
                    Ok(())
                }) as gnom_core::traits::BoxFuture<'_, Result<(), DomainError>>
            };

            let fetch_result = ctx
                .billing_source
                .fetch_daily_slice(
                    &account,
                    run.id,
                    *win_start,
                    *win_end,
                    slice,
                    &mut quota_guard,
                )
                .await;

            match fetch_result {
                Ok(facts) => {
                    let mut tx = TenantTx::begin(&ctx.db_pool, job.tenant_id).await?;
                    let written = replace_window_slice_facts(
                        &mut tx,
                        account_id,
                        CostSourceType::AwsCostExplorer,
                        slice,
                        *win_start,
                        *win_end,
                        &facts,
                    )
                    .await?;
                    record_checkpoint_committed(
                        &mut tx, run.id, account_id, *win_start, *win_end, slice, written,
                    )
                    .await?;
                    tx.commit().await?;
                    total_rows_written += written;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let next_acct_status = match &err {
                        DomainError::AwsAuthFailed(_) => SyncStatus::AuthError,
                        _ => SyncStatus::Degraded,
                    };
                    if let Ok(mut tx) = TenantTx::begin(&ctx.db_pool, job.tenant_id).await {
                        let _ = update_sync_status(
                            &mut tx,
                            account_id,
                            next_acct_status,
                            Some(&msg),
                            false,
                        )
                        .await;
                        // Only mark ingestion_run failed when non-retryable; retryable failures resume checkpoints.
                        if !is_retryable_error(&err) {
                            let _ = fail_ingestion_run(&mut tx, run.id, &msg).await;
                        }
                        let _ = tx.commit().await;
                    }
                    return Err(err);
                }
            }
        }

        // Run deterministic intra-source reconciliation across all 4 slices for this window.
        let sums = {
            let mut tx = TenantTx::begin(&ctx.db_pool, job.tenant_id).await?;
            let s = fetch_slice_window_sums(
                &mut tx,
                account_id,
                CostSourceType::AwsCostExplorer,
                *win_start,
                *win_end,
            )
            .await?;
            tx.commit().await?;
            s
        };
        let rec = verify_ce_window_reconciliation(*win_start, *win_end, &sums, tolerance);
        if rec.status == ReconciliationStatus::Mismatch {
            metrics::counter!("gnom_reconciliation_mismatch_total").increment(1);
        }
        window_reconciliations.push(rec);
    }

    // Aggregate reconciliation status: Verified ONLY if EVERY window verified.
    let final_rec_status = if window_reconciliations
        .iter()
        .any(|r| r.status == ReconciliationStatus::Mismatch)
    {
        ReconciliationStatus::Mismatch
    } else if window_reconciliations
        .iter()
        .all(|r| r.status == ReconciliationStatus::Verified)
    {
        ReconciliationStatus::Verified
    } else {
        ReconciliationStatus::Incomplete
    };

    let final_account_status = match final_rec_status {
        ReconciliationStatus::Verified | ReconciliationStatus::Incomplete => SyncStatus::Healthy,
        ReconciliationStatus::Mismatch | ReconciliationStatus::Pending => SyncStatus::Degraded,
    };

    let details = json!({
        "windows": window_reconciliations,
        "overall_status": final_rec_status,
    });

    let mut tx = TenantTx::begin(&ctx.db_pool, job.tenant_id).await?;
    complete_ingestion_run(
        &mut tx,
        run.id,
        final_rec_status,
        &details,
        total_rows_written,
    )
    .await?;
    update_sync_status(&mut tx, account_id, final_account_status, None, true).await?;
    tx.commit().await?;

    Ok(())
}

/// Runs the durable PostgreSQL worker loop (`LISTEN gnom_jobs_wakeup` + 2s polling fallback)
/// with graceful shutdown draining in-flight jobs.
pub async fn run_worker_loop(
    ctx: WorkerContext,
    concurrency: usize,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), DomainError> {
    let mut handles = Vec::with_capacity(concurrency);

    for slot in 0..concurrency {
        let mut slot_ctx = ctx.clone();
        slot_ctx.worker_id = format!("{}-slot-{slot}", ctx.worker_id);
        let mut slot_shutdown = shutdown.clone();

        handles.push(tokio::spawn(async move {
            let mut listener = listen_for_wakeups(&slot_ctx.db_pool).await.ok();
            loop {
                if *slot_shutdown.borrow() {
                    break;
                }

                match claim_next_job(&slot_ctx.db_pool, &slot_ctx.worker_id, slot_ctx.lease_seconds)
                    .await
                {
                    Ok(Some(job)) => {
                        if let Err(err) = process_claimed_job(&slot_ctx, &job).await {
                            tracing::error!(error = %err, job_id = %job.id, "job handler returned error");
                        }
                        continue;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::error!(error = %err, "failed to claim next job");
                    }
                }

                // Wait for PostgreSQL NOTIFY wakeup or 2-second poll fallback or shutdown signal.
                tokio::select! {
                    _ = slot_shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    _ = async {
                        if let Some(ref mut l) = listener {
                            if l.recv().await.is_err() {
                                listener = listen_for_wakeups(&slot_ctx.db_pool).await.ok();
                            }
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                }
            }
        }));
    }

    // Periodic scheduler task (enqueues daily incremental syncs + partition maintenance).
    let sched_pool = ctx.db_pool.clone();
    let sched_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = interval.tick() => {
                    if *shutdown.borrow() {
                        break;
                    }
                    if let Ok(accounts) = list_active_accounts_for_scheduler(&sched_pool).await {
                        let day_key = Utc::now().format("%Y-%m-%d").to_string();
                        for (tenant_id, account_id) in accounts {
                            if let Ok(mut tx) = TenantTx::begin(&sched_pool, tenant_id).await {
                                let _ = enqueue_job(
                                    &mut tx,
                                    &EnqueueJob {
                                        job_type: JOB_TYPE_INCREMENTAL_CE.to_owned(),
                                        dedupe_key: Some(format!("sched:inc:{account_id}:{day_key}")),
                                        payload: json!({ "cloud_account_id": account_id.0 }),
                                        traceparent: None,
                                        max_attempts: 5,
                                        run_after: Utc::now(),
                                    },
                                )
                                .await;
                                let _ = tx.commit().await;
                            }
                        }
                    }
                    let today = Utc::now().date_naive();
                    let start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
                    let mut end = start;
                    for _ in 0..4 {
                        end = next_month_start(end);
                    }
                    let _ = ensure_monthly_partitions(&sched_pool, start, end).await;
                }
            }
        }
    });

    for h in handles {
        let _ = h.await;
    }
    let _ = sched_handle.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_twelve_monthly_windows_cleanly() {
        let as_of = NaiveDate::from_ymd_opt(2026, 3, 15).expect("date");
        let windows = monthly_backfill_windows(as_of, 12);
        assert_eq!(windows.len(), 12);
        assert_eq!(
            windows[0].0,
            NaiveDate::from_ymd_opt(2025, 4, 1).expect("d")
        );
        assert_eq!(
            windows[0].1,
            NaiveDate::from_ymd_opt(2025, 5, 1).expect("d")
        );
        assert_eq!(
            windows[11].0,
            NaiveDate::from_ymd_opt(2026, 3, 1).expect("d")
        );
        assert_eq!(windows[11].1, as_of);
    }

    #[test]
    fn incremental_includes_prior_month_during_first_ten_days() {
        let early = NaiveDate::from_ymd_opt(2026, 4, 5).expect("date");
        let wins = incremental_windows(early);
        assert_eq!(wins.len(), 2);
        assert_eq!(
            wins[0],
            (
                NaiveDate::from_ymd_opt(2026, 3, 1).expect("d"),
                NaiveDate::from_ymd_opt(2026, 4, 1).expect("d")
            )
        );
        assert_eq!(
            wins[1],
            (NaiveDate::from_ymd_opt(2026, 3, 31).expect("d"), early)
        );

        let mid = NaiveDate::from_ymd_opt(2026, 4, 15).expect("date");
        let mid_wins = incremental_windows(mid);
        assert_eq!(mid_wins.len(), 1);
    }
}
