use gnom_core::TenantId;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::error::DbError;

/// Transaction wrapper enforcing PostgreSQL Row-Level Security (`app.current_tenant_id`)
/// using transaction-local `set_config(..., is_local = true)` so tenant scope can never
/// leak across pooled connections.
pub struct TenantTx<'a> {
    tenant_id: TenantId,
    tx: Transaction<'a, Postgres>,
}

impl<'a> TenantTx<'a> {
    pub async fn begin(pool: &'a PgPool, tenant_id: TenantId) -> Result<Self, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT set_config('app.current_tenant_id', $1, true)")
            .bind(tenant_id.0.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(Self { tenant_id, tx })
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx
    }

    pub async fn commit(self) -> Result<(), DbError> {
        self.tx.commit().await?;
        Ok(())
    }

    pub async fn rollback(self) -> Result<(), DbError> {
        self.tx.rollback().await?;
        Ok(())
    }
}
