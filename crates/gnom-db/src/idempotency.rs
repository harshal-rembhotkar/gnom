use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::Row;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

#[derive(Debug, Clone)]
pub struct CachedIdempotentResponse {
    pub request_hash: String,
    pub response_status: i32,
    pub response_body: Value,
}

pub async fn get_idempotent_response(
    tx: &mut TenantTx<'_>,
    key: &str,
) -> Result<Option<CachedIdempotentResponse>, DbError> {
    let tenant_id = tx.tenant_id();
    let maybe_row = sqlx::query(
        "SELECT request_hash, response_status, response_body
         FROM idempotency_keys
         WHERE tenant_id = $1
           AND key = $2
           AND expires_at > now()",
    )
    .bind(tenant_id.0)
    .bind(key)
    .fetch_optional(tx.conn())
    .await?;

    let Some(row) = maybe_row else {
        return Ok(None);
    };

    Ok(Some(CachedIdempotentResponse {
        request_hash: row.try_get("request_hash")?,
        response_status: row.try_get("response_status")?,
        response_body: row.try_get("response_body")?,
    }))
}

#[derive(Debug)]
pub struct SaveIdempotentResponse<'a> {
    pub key: &'a str,
    pub method: &'a str,
    pub path: &'a str,
    pub request_hash: &'a str,
    pub response_status: i32,
    pub response_body: &'a Value,
    pub ttl_hours: i64,
}

pub async fn save_idempotent_response(
    tx: &mut TenantTx<'_>,
    input: &SaveIdempotentResponse<'_>,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    let expires_at = Utc::now() + Duration::hours(input.ttl_hours.max(1));
    sqlx::query(
        "INSERT INTO idempotency_keys (
            tenant_id, key, method, path, request_hash, response_status, response_body, expires_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (tenant_id, key) DO UPDATE
            SET request_hash = EXCLUDED.request_hash,
                response_status = EXCLUDED.response_status,
                response_body = EXCLUDED.response_body,
                expires_at = EXCLUDED.expires_at",
    )
    .bind(tenant_id.0)
    .bind(input.key)
    .bind(input.method)
    .bind(input.path)
    .bind(input.request_hash)
    .bind(input.response_status)
    .bind(input.response_body)
    .bind(expires_at)
    .execute(tx.conn())
    .await?;
    Ok(())
}
