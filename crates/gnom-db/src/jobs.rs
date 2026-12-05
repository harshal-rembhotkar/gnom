use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use gnom_core::{JobId, JobRecord, JobStatus, TenantId};
use serde_json::Value;
use sqlx::{PgPool, Row, postgres::PgListener, postgres::PgRow};
use uuid::Uuid;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

pub const JOB_TYPE_BACKFILL_CE: &str = "backfill_cost_explorer";
pub const JOB_TYPE_INCREMENTAL_CE: &str = "incremental_sync_cost_explorer";
pub const JOB_TYPE_ENSURE_PARTITIONS: &str = "ensure_partitions";

#[derive(Debug, Clone)]
pub struct EnqueueJob {
    pub job_type: String,
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub traceparent: Option<String>,
    pub max_attempts: i32,
    pub run_after: DateTime<Utc>,
}

fn map_job(row: &PgRow) -> Result<JobRecord, DbError> {
    let status: String = row.try_get("status")?;
    Ok(JobRecord {
        id: JobId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        job_type: row.try_get("job_type")?,
        dedupe_key: row.try_get("dedupe_key")?,
        payload: row.try_get("payload")?,
        traceparent: row.try_get("traceparent")?,
        status: JobStatus::from_str(&status)?,
        attempts: row.try_get("attempts")?,
        max_attempts: row.try_get("max_attempts")?,
        run_after: row.try_get("run_after")?,
        lease_expires_at: row.try_get("lease_expires_at")?,
        locked_by: row.try_get("locked_by")?,
        last_error: row.try_get("last_error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Enqueues a durable job inside the active tenant transaction.
/// Returns `Ok(None)` if an active (`queued` or `running`) job with the same `dedupe_key` exists.
pub async fn enqueue_job(
    tx: &mut TenantTx<'_>,
    input: &EnqueueJob,
) -> Result<Option<JobRecord>, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    let maybe_row = sqlx::query(
        "INSERT INTO jobs (
            id, tenant_id, job_type, dedupe_key, payload, traceparent,
            status, attempts, max_attempts, run_after
         )
         VALUES ($1, $2, $3, $4, $5, $6, 'queued', 0, $7, $8)
         ON CONFLICT (dedupe_key) WHERE dedupe_key IS NOT NULL AND status IN ('queued', 'running')
         DO NOTHING
         RETURNING id, tenant_id, job_type, dedupe_key, payload, traceparent,
                   status, attempts, max_attempts, run_after, lease_expires_at,
                   locked_by, last_error, created_at, updated_at",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(&input.job_type)
    .bind(&input.dedupe_key)
    .bind(&input.payload)
    .bind(&input.traceparent)
    .bind(input.max_attempts.max(1))
    .bind(input.run_after)
    .fetch_optional(tx.conn())
    .await?;

    if maybe_row.is_some() {
        metrics::counter!("gnom_jobs_enqueued_total", "job_type" => input.job_type.clone())
            .increment(1);
    }

    maybe_row.as_ref().map(map_job).transpose()
}

/// Atomically reclaims expired leases and claims the next due job using `FOR UPDATE SKIP LOCKED`.
pub async fn claim_next_job(
    pool: &PgPool,
    worker_id: &str,
    lease_seconds: i32,
) -> Result<Option<JobRecord>, DbError> {
    let maybe_row = sqlx::query(
        "SELECT id, tenant_id, job_type, dedupe_key, payload, traceparent,
                status, attempts, max_attempts, run_after, lease_expires_at,
                locked_by, last_error, created_at, updated_at, reclaimed_count
         FROM gnom_claim_next_job($1, $2)",
    )
    .bind(worker_id)
    .bind(lease_seconds.max(1))
    .fetch_optional(pool)
    .await?;

    let Some(row) = maybe_row else {
        return Ok(None);
    };

    let reclaimed: i32 = row.try_get("reclaimed_count")?;
    if reclaimed > 0 {
        metrics::counter!("gnom_jobs_reclaimed_total").increment(reclaimed as u64);
    }

    Ok(Some(map_job(&row)?))
}

/// Extends an active worker lease heartbeat for a running job.
pub async fn renew_lease(
    tx: &mut TenantTx<'_>,
    job_id: JobId,
    worker_id: &str,
    lease_seconds: i32,
) -> Result<bool, DbError> {
    let tenant_id = tx.tenant_id();
    let res = sqlx::query(
        "UPDATE jobs
         SET lease_expires_at = now() + make_interval(secs => $4),
             updated_at = now()
         WHERE tenant_id = $1
           AND id = $2
           AND status = 'running'
           AND locked_by = $3",
    )
    .bind(tenant_id.0)
    .bind(job_id.0)
    .bind(worker_id)
    .bind(lease_seconds.max(1))
    .execute(tx.conn())
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn mark_succeeded(
    tx: &mut TenantTx<'_>,
    job_id: JobId,
    worker_id: &str,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "UPDATE jobs
         SET status = 'succeeded',
             locked_by = NULL,
             lease_expires_at = NULL,
             last_error = NULL,
             updated_at = now()
         WHERE tenant_id = $1 AND id = $2 AND locked_by = $3",
    )
    .bind(tenant_id.0)
    .bind(job_id.0)
    .bind(worker_id)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Marks a job failed: schedules exponential backoff retry if retryable and attempts remain,
/// otherwise transitions to `dead_letter`.
pub async fn mark_failed(
    tx: &mut TenantTx<'_>,
    job: &JobRecord,
    worker_id: &str,
    error_message: &str,
    retryable: bool,
    backoff_seconds: i64,
) -> Result<JobStatus, DbError> {
    let tenant_id = tx.tenant_id();
    let next_status = if retryable && job.attempts < job.max_attempts {
        JobStatus::Queued
    } else {
        JobStatus::DeadLetter
    };
    let next_run = Utc::now() + Duration::seconds(backoff_seconds.max(1));

    sqlx::query(
        "UPDATE jobs
         SET status = $4,
             locked_by = NULL,
             lease_expires_at = NULL,
             run_after = CASE WHEN $4 = 'queued' THEN $5 ELSE run_after END,
             last_error = $6,
             updated_at = now()
         WHERE tenant_id = $1 AND id = $2 AND locked_by = $3",
    )
    .bind(tenant_id.0)
    .bind(job.id.0)
    .bind(worker_id)
    .bind(next_status.as_str())
    .bind(next_run)
    .bind(error_message)
    .execute(tx.conn())
    .await?;

    if next_status == JobStatus::DeadLetter {
        metrics::counter!("gnom_jobs_dead_letter_total", "job_type" => job.job_type.clone())
            .increment(1);
    }

    Ok(next_status)
}

pub async fn count_active_tenant_jobs(
    tx: &mut TenantTx<'_>,
    job_type: Option<&str>,
) -> Result<i64, DbError> {
    let tenant_id = tx.tenant_id();
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM jobs
         WHERE tenant_id = $1
           AND status IN ('queued', 'running')
           AND ($2::text IS NULL OR job_type = $2)",
    )
    .bind(tenant_id.0)
    .bind(job_type)
    .fetch_one(tx.conn())
    .await?;
    Ok(count)
}

pub async fn list_dead_letter_jobs(
    tx: &mut TenantTx<'_>,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<(Vec<JobRecord>, bool), DbError> {
    let tenant_id = tx.tenant_id();
    let clamped = limit.clamp(1, 100);
    let fetch_limit = clamped + 1;
    let rows = if let Some((ts, id)) = cursor {
        sqlx::query(
            "SELECT id, tenant_id, job_type, dedupe_key, payload, traceparent,
                    status, attempts, max_attempts, run_after, lease_expires_at,
                    locked_by, last_error, created_at, updated_at
             FROM jobs
             WHERE tenant_id = $1
               AND status = 'dead_letter'
               AND (created_at, id) < ($2, $3)
             ORDER BY created_at DESC, id DESC
             LIMIT $4",
        )
        .bind(tenant_id.0)
        .bind(ts)
        .bind(id)
        .bind(fetch_limit)
        .fetch_all(tx.conn())
        .await?
    } else {
        sqlx::query(
            "SELECT id, tenant_id, job_type, dedupe_key, payload, traceparent,
                    status, attempts, max_attempts, run_after, lease_expires_at,
                    locked_by, last_error, created_at, updated_at
             FROM jobs
             WHERE tenant_id = $1
               AND status = 'dead_letter'
             ORDER BY created_at DESC, id DESC
             LIMIT $2",
        )
        .bind(tenant_id.0)
        .bind(fetch_limit)
        .fetch_all(tx.conn())
        .await?
    };

    let has_more = rows.len() as i64 > clamped;
    let mut out = Vec::with_capacity(rows.len().min(clamped as usize));
    for row in rows.into_iter().take(clamped as usize) {
        out.push(map_job(&row)?);
    }
    Ok((out, has_more))
}

/// Resets a dead-letter job back to `queued` with `attempts = 0` inside the tenant scope.
pub async fn replay_dead_letter_job(
    tx: &mut TenantTx<'_>,
    job_id: JobId,
) -> Result<Option<JobRecord>, DbError> {
    let tenant_id = tx.tenant_id();
    let maybe_row = sqlx::query(
        "UPDATE jobs
         SET status = 'queued',
             attempts = 0,
             run_after = now(),
             locked_by = NULL,
             lease_expires_at = NULL,
             last_error = NULL,
             updated_at = now()
         WHERE tenant_id = $1
           AND id = $2
           AND status = 'dead_letter'
         RETURNING id, tenant_id, job_type, dedupe_key, payload, traceparent,
                   status, attempts, max_attempts, run_after, lease_expires_at,
                   locked_by, last_error, created_at, updated_at",
    )
    .bind(tenant_id.0)
    .bind(job_id.0)
    .fetch_optional(tx.conn())
    .await?;

    if maybe_row.is_some() {
        sqlx::query("SELECT pg_notify('gnom_jobs_wakeup', $1)")
            .bind(job_id.0.to_string())
            .execute(tx.conn())
            .await?;
    }

    maybe_row.as_ref().map(map_job).transpose()
}

/// Connects a PostgreSQL `LISTEN gnom_jobs_wakeup` channel as a low-latency wake-up optimization.
pub async fn listen_for_wakeups(pool: &PgPool) -> Result<PgListener, DbError> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen("gnom_jobs_wakeup").await?;
    Ok(listener)
}
