use gnom_core::UserId;
use serde_json::Value;
use uuid::Uuid;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

/// Appends an immutable audit record within the active tenant transaction.
pub async fn record_audit_event(
    tx: &mut TenantTx<'_>,
    actor_user_id: Option<UserId>,
    action: &str,
    resource_type: &str,
    resource_id: Option<&str>,
    metadata: &Value,
    request_id: Option<&str>,
) -> Result<Uuid, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "INSERT INTO audit_logs (
            id, tenant_id, actor_user_id, action, resource_type, resource_id, metadata, request_id
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(actor_user_id.map(|u| u.0))
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(metadata)
    .bind(request_id)
    .execute(tx.conn())
    .await?;
    Ok(id)
}
