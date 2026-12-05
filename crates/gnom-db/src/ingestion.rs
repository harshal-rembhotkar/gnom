use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use gnom_core::{
    CheckpointStatus, CloudAccountId, CostSliceType, CostSourceType, IngestionCheckpoint,
    IngestionRun, IngestionRunId, IngestionRunKind, IngestionRunStatus, ReconciliationStatus,
    TenantId,
};
use serde_json::Value;
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

fn map_ingestion_run(row: &PgRow) -> Result<IngestionRun, DbError> {
    let source_type: String = row.try_get("source_type")?;
    let run_kind: String = row.try_get("run_kind")?;
    let status: String = row.try_get("status")?;
    let rec_status: String = row.try_get("reconciliation_status")?;
    Ok(IngestionRun {
        id: IngestionRunId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        cloud_account_id: CloudAccountId(row.try_get("cloud_account_id")?),
        source_type: CostSourceType::from_str(&source_type)?,
        run_kind: IngestionRunKind::from_str(&run_kind)?,
        window_start: row.try_get("window_start")?,
        window_end: row.try_get("window_end")?,
        manifest_etag: row.try_get("manifest_etag")?,
        status: IngestionRunStatus::from_str(&status)?,
        reconciliation_status: ReconciliationStatus::from_str(&rec_status)?,
        reconciliation_details: row.try_get("reconciliation_details")?,
        rows_processed: row.try_get("rows_processed")?,
        error_message: row.try_get("error_message")?,
        started_at: row.try_get("started_at")?,
        completed_at: row.try_get("completed_at")?,
    })
}

pub async fn create_ingestion_run(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    source_type: CostSourceType,
    run_kind: IngestionRunKind,
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<IngestionRun, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    let row = sqlx::query(
        "INSERT INTO ingestion_runs (
            id, tenant_id, cloud_account_id, source_type, run_kind,
            window_start, window_end, status, reconciliation_status
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'running', 'pending')
         RETURNING id, tenant_id, cloud_account_id, source_type, run_kind,
                   window_start, window_end, manifest_etag, status,
                   reconciliation_status, reconciliation_details, rows_processed,
                   error_message, started_at, completed_at",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(source_type.as_str())
    .bind(run_kind.as_str())
    .bind(window_start)
    .bind(window_end)
    .fetch_one(tx.conn())
    .await?;

    map_ingestion_run(&row)
}

pub async fn get_or_resume_running_run(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    source_type: CostSourceType,
    run_kind: IngestionRunKind,
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<IngestionRun, DbError> {
    let tenant_id = tx.tenant_id();
    let existing = sqlx::query(
        "SELECT id, tenant_id, cloud_account_id, source_type, run_kind,
                window_start, window_end, manifest_etag, status,
                reconciliation_status, reconciliation_details, rows_processed,
                error_message, started_at, completed_at
         FROM ingestion_runs
         WHERE tenant_id = $1
           AND cloud_account_id = $2
           AND source_type = $3
           AND run_kind = $4
           AND window_start = $5
           AND window_end = $6
           AND status = 'running'
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(source_type.as_str())
    .bind(run_kind.as_str())
    .bind(window_start)
    .bind(window_end)
    .fetch_optional(tx.conn())
    .await?;

    if let Some(row) = existing {
        return map_ingestion_run(&row);
    }

    create_ingestion_run(
        tx,
        account_id,
        source_type,
        run_kind,
        window_start,
        window_end,
    )
    .await
}

pub async fn is_checkpoint_committed(
    tx: &mut TenantTx<'_>,
    run_id: IngestionRunId,
    window_start: NaiveDate,
    window_end: NaiveDate,
    slice_type: CostSliceType,
) -> Result<bool, DbError> {
    let tenant_id = tx.tenant_id();
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM ingestion_checkpoints
            WHERE tenant_id = $1
              AND ingestion_run_id = $2
              AND window_start = $3
              AND window_end = $4
              AND slice_type = $5
              AND status = 'committed'
         )",
    )
    .bind(tenant_id.0)
    .bind(run_id.0)
    .bind(window_start)
    .bind(window_end)
    .bind(slice_type.as_str())
    .fetch_one(tx.conn())
    .await?;
    Ok(exists)
}

#[allow(clippy::too_many_arguments)]
pub async fn record_checkpoint_committed(
    tx: &mut TenantTx<'_>,
    run_id: IngestionRunId,
    account_id: CloudAccountId,
    window_start: NaiveDate,
    window_end: NaiveDate,
    slice_type: CostSliceType,
    rows_written: i64,
) -> Result<IngestionCheckpoint, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    let row = sqlx::query(
        "INSERT INTO ingestion_checkpoints (
            id, tenant_id, ingestion_run_id, cloud_account_id,
            window_start, window_end, slice_type, status, rows_written, committed_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'committed', $8, now())
         ON CONFLICT (ingestion_run_id, window_start, window_end, slice_type) DO UPDATE
            SET status = 'committed',
                rows_written = EXCLUDED.rows_written,
                committed_at = now()
         RETURNING id, tenant_id, ingestion_run_id, cloud_account_id,
                   window_start, window_end, slice_type, status, rows_written, committed_at",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(run_id.0)
    .bind(account_id.0)
    .bind(window_start)
    .bind(window_end)
    .bind(slice_type.as_str())
    .bind(rows_written)
    .fetch_one(tx.conn())
    .await?;

    let slice_str: String = row.try_get("slice_type")?;
    let status_str: String = row.try_get("status")?;
    Ok(IngestionCheckpoint {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        ingestion_run_id: IngestionRunId(row.try_get("ingestion_run_id")?),
        cloud_account_id: CloudAccountId(row.try_get("cloud_account_id")?),
        window_start: row.try_get("window_start")?,
        window_end: row.try_get("window_end")?,
        slice_type: CostSliceType::from_str(&slice_str)?,
        status: CheckpointStatus::from_str(&status_str)?,
        rows_written: row.try_get("rows_written")?,
        committed_at: row.try_get("committed_at")?,
    })
}

pub async fn complete_ingestion_run(
    tx: &mut TenantTx<'_>,
    run_id: IngestionRunId,
    reconciliation_status: ReconciliationStatus,
    reconciliation_details: &Value,
    rows_processed: i64,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "UPDATE ingestion_runs
         SET status = 'completed',
             reconciliation_status = $3,
             reconciliation_details = $4,
             rows_processed = $5,
             completed_at = now()
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id.0)
    .bind(run_id.0)
    .bind(reconciliation_status.as_str())
    .bind(reconciliation_details)
    .bind(rows_processed)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn fail_ingestion_run(
    tx: &mut TenantTx<'_>,
    run_id: IngestionRunId,
    error_message: &str,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "UPDATE ingestion_runs
         SET status = 'failed',
             error_message = $3,
             completed_at = now()
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id.0)
    .bind(run_id.0)
    .bind(error_message)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn list_ingestion_runs(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<(Vec<IngestionRun>, bool), DbError> {
    let tenant_id = tx.tenant_id();
    let clamped = limit.clamp(1, 100);
    let fetch_limit = clamped + 1;
    let rows = if let Some((ts, id)) = cursor {
        sqlx::query(
            "SELECT id, tenant_id, cloud_account_id, source_type, run_kind,
                    window_start, window_end, manifest_etag, status,
                    reconciliation_status, reconciliation_details, rows_processed,
                    error_message, started_at, completed_at
             FROM ingestion_runs
             WHERE tenant_id = $1 AND cloud_account_id = $2
               AND (started_at, id) < ($3, $4)
             ORDER BY started_at DESC, id DESC
             LIMIT $5",
        )
        .bind(tenant_id.0)
        .bind(account_id.0)
        .bind(ts)
        .bind(id)
        .bind(fetch_limit)
        .fetch_all(tx.conn())
        .await?
    } else {
        sqlx::query(
            "SELECT id, tenant_id, cloud_account_id, source_type, run_kind,
                    window_start, window_end, manifest_etag, status,
                    reconciliation_status, reconciliation_details, rows_processed,
                    error_message, started_at, completed_at
             FROM ingestion_runs
             WHERE tenant_id = $1 AND cloud_account_id = $2
             ORDER BY started_at DESC, id DESC
             LIMIT $3",
        )
        .bind(tenant_id.0)
        .bind(account_id.0)
        .bind(fetch_limit)
        .fetch_all(tx.conn())
        .await?
    };

    let has_more = rows.len() as i64 > clamped;
    let mut out = Vec::with_capacity(rows.len().min(clamped as usize));
    for row in rows.into_iter().take(clamped as usize) {
        out.push(map_ingestion_run(&row)?);
    }
    Ok((out, has_more))
}

pub async fn latest_reconciliation_status(
    tx: &mut TenantTx<'_>,
    account_id: Option<CloudAccountId>,
) -> Result<ReconciliationStatus, DbError> {
    let tenant_id = tx.tenant_id();
    let maybe_status: Option<String> = sqlx::query_scalar(
        "SELECT reconciliation_status
         FROM ingestion_runs
         WHERE tenant_id = $1
           AND status = 'completed'
           AND ($2::uuid IS NULL OR cloud_account_id = $2)
         ORDER BY completed_at DESC NULLS LAST
         LIMIT 1",
    )
    .bind(tenant_id.0)
    .bind(account_id.map(|id| id.0))
    .fetch_optional(tx.conn())
    .await?;

    match maybe_status {
        Some(s) => Ok(ReconciliationStatus::from_str(&s)?),
        None => Ok(ReconciliationStatus::Pending),
    }
}
