use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use gnom_core::{
    CloudAccount, CloudAccountId, CloudProvider, LinkedAccount, PermissionTier, SyncStatus,
    TenantId,
};
use serde_json::Value;
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use crate::error::DbError;
use crate::tenant_tx::TenantTx;

#[derive(Debug, Clone)]
pub struct OnboardingIntent {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub provider: CloudProvider,
    pub external_id: String,
    pub permission_tier: PermissionTier,
    pub expires_at: DateTime<Utc>,
    pub used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewCloudAccount {
    pub display_name: String,
    pub external_account_id: String,
    pub role_arn: String,
    pub external_id: String,
    pub permission_tier: PermissionTier,
    pub has_organizations_access: bool,
    pub sync_status: SyncStatus,
}

fn map_cloud_account(row: &PgRow) -> Result<CloudAccount, DbError> {
    let provider: String = row.try_get("provider")?;
    let tier: String = row.try_get("permission_tier")?;
    let status: String = row.try_get("sync_status")?;
    Ok(CloudAccount {
        id: CloudAccountId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        provider: CloudProvider::from_str(&provider)?,
        display_name: row.try_get("display_name")?,
        external_account_id: row.try_get("external_account_id")?,
        role_arn: row.try_get("role_arn")?,
        external_id: row.try_get("external_id")?,
        permission_tier: PermissionTier::from_str(&tier)?,
        has_organizations_access: row.try_get("has_organizations_access")?,
        export_config: row.try_get::<Value, _>("export_config")?,
        sync_status: SyncStatus::from_str(&status)?,
        last_error: row.try_get("last_error")?,
        last_synced_at: row.try_get("last_synced_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub async fn create_onboarding_intent(
    tx: &mut TenantTx<'_>,
    provider: CloudProvider,
    external_id: &str,
    permission_tier: PermissionTier,
    ttl_hours: i64,
) -> Result<OnboardingIntent, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    let expires_at = Utc::now() + Duration::hours(ttl_hours);
    sqlx::query(
        "INSERT INTO onboarding_intents (id, tenant_id, provider, external_id, permission_tier, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(provider.as_str())
    .bind(external_id)
    .bind(permission_tier.as_str())
    .bind(expires_at)
    .execute(tx.conn())
    .await?;

    Ok(OnboardingIntent {
        id,
        tenant_id,
        provider,
        external_id: external_id.to_owned(),
        permission_tier,
        expires_at,
        used_at: None,
    })
}

pub async fn consume_onboarding_intent(
    tx: &mut TenantTx<'_>,
    intent_id: Uuid,
) -> Result<OnboardingIntent, DbError> {
    let tenant_id = tx.tenant_id();
    let maybe_row = sqlx::query(
        "UPDATE onboarding_intents
         SET used_at = now()
         WHERE id = $1
           AND tenant_id = $2
           AND used_at IS NULL
           AND expires_at > now()
         RETURNING id, tenant_id, provider, external_id, permission_tier, expires_at, used_at",
    )
    .bind(intent_id)
    .bind(tenant_id.0)
    .fetch_optional(tx.conn())
    .await?;

    let Some(row) = maybe_row else {
        return Err(DbError::NotFound(
            "onboarding intent not found, expired, or already used".to_owned(),
        ));
    };

    let provider: String = row.try_get("provider")?;
    let tier: String = row.try_get("permission_tier")?;
    Ok(OnboardingIntent {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        provider: CloudProvider::from_str(&provider)?,
        external_id: row.try_get("external_id")?,
        permission_tier: PermissionTier::from_str(&tier)?,
        expires_at: row.try_get("expires_at")?,
        used_at: row.try_get("used_at")?,
    })
}

pub async fn insert_cloud_account(
    tx: &mut TenantTx<'_>,
    input: &NewCloudAccount,
) -> Result<CloudAccount, DbError> {
    let id = Uuid::new_v4();
    let tenant_id = tx.tenant_id();
    let row = sqlx::query(
        "INSERT INTO cloud_accounts (
            id, tenant_id, provider, display_name, external_account_id,
            role_arn, external_id, permission_tier, has_organizations_access, sync_status
         )
         VALUES ($1, $2, 'aws', $3, $4, $5, $6, $7, $8, $9)
         RETURNING id, tenant_id, provider, display_name, external_account_id,
                   role_arn, external_id, permission_tier, has_organizations_access,
                   export_config, sync_status, last_error, last_synced_at, created_at, updated_at",
    )
    .bind(id)
    .bind(tenant_id.0)
    .bind(&input.display_name)
    .bind(&input.external_account_id)
    .bind(&input.role_arn)
    .bind(&input.external_id)
    .bind(input.permission_tier.as_str())
    .bind(input.has_organizations_access)
    .bind(input.sync_status.as_str())
    .fetch_one(tx.conn())
    .await?;

    map_cloud_account(&row)
}

pub async fn get_cloud_account(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
) -> Result<Option<CloudAccount>, DbError> {
    let tenant_id = tx.tenant_id();
    let maybe_row = sqlx::query(
        "SELECT id, tenant_id, provider, display_name, external_account_id,
                role_arn, external_id, permission_tier, has_organizations_access,
                export_config, sync_status, last_error, last_synced_at, created_at, updated_at
         FROM cloud_accounts
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .fetch_optional(tx.conn())
    .await?;

    maybe_row.as_ref().map(map_cloud_account).transpose()
}

pub async fn list_cloud_accounts(
    tx: &mut TenantTx<'_>,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<(Vec<CloudAccount>, bool), DbError> {
    let tenant_id = tx.tenant_id();
    let fetch_limit = limit.clamp(1, 100) + 1;
    let rows = if let Some((ts, id)) = cursor {
        sqlx::query(
            "SELECT id, tenant_id, provider, display_name, external_account_id,
                    role_arn, external_id, permission_tier, has_organizations_access,
                    export_config, sync_status, last_error, last_synced_at, created_at, updated_at
             FROM cloud_accounts
             WHERE tenant_id = $1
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
            "SELECT id, tenant_id, provider, display_name, external_account_id,
                    role_arn, external_id, permission_tier, has_organizations_access,
                    export_config, sync_status, last_error, last_synced_at, created_at, updated_at
             FROM cloud_accounts
             WHERE tenant_id = $1
             ORDER BY created_at DESC, id DESC
             LIMIT $2",
        )
        .bind(tenant_id.0)
        .bind(fetch_limit)
        .fetch_all(tx.conn())
        .await?
    };

    let has_more = rows.len() as i64 > limit.clamp(1, 100);
    let mut accounts = Vec::with_capacity(rows.len().min(limit.clamp(1, 100) as usize));
    for row in rows.into_iter().take(limit.clamp(1, 100) as usize) {
        accounts.push(map_cloud_account(&row)?);
    }
    Ok((accounts, has_more))
}

pub async fn update_sync_status(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    status: SyncStatus,
    last_error: Option<&str>,
    mark_synced_now: bool,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "UPDATE cloud_accounts
         SET sync_status = $3,
             last_error = $4,
             last_synced_at = CASE WHEN $5 THEN now() ELSE last_synced_at END,
             updated_at = now()
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .bind(status.as_str())
    .bind(last_error)
    .bind(mark_synced_now)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn upsert_linked_accounts(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
    linked: &[LinkedAccount],
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    for item in linked {
        sqlx::query(
            "INSERT INTO linked_accounts (
                tenant_id, cloud_account_id, sub_account_id, account_name, account_email, status, discovered_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, now())
             ON CONFLICT (tenant_id, cloud_account_id, sub_account_id) DO UPDATE
                SET account_name = EXCLUDED.account_name,
                    account_email = EXCLUDED.account_email,
                    status = EXCLUDED.status,
                    discovered_at = now()",
        )
        .bind(tenant_id.0)
        .bind(account_id.0)
        .bind(&item.sub_account_id)
        .bind(&item.account_name)
        .bind(&item.account_email)
        .bind(&item.status)
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

pub async fn list_linked_accounts(
    tx: &mut TenantTx<'_>,
    account_id: CloudAccountId,
) -> Result<Vec<LinkedAccount>, DbError> {
    let tenant_id = tx.tenant_id();
    let rows = sqlx::query(
        "SELECT tenant_id, cloud_account_id, sub_account_id, account_name, account_email, status, discovered_at
         FROM linked_accounts
         WHERE tenant_id = $1 AND cloud_account_id = $2
         ORDER BY account_name ASC, sub_account_id ASC",
    )
    .bind(tenant_id.0)
    .bind(account_id.0)
    .fetch_all(tx.conn())
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(LinkedAccount {
            tenant_id: TenantId(row.try_get("tenant_id")?),
            cloud_account_id: CloudAccountId(row.try_get("cloud_account_id")?),
            sub_account_id: row.try_get("sub_account_id")?,
            account_name: row.try_get("account_name")?,
            account_email: row.try_get("account_email")?,
            status: row.try_get("status")?,
            discovered_at: row.try_get("discovered_at")?,
        });
    }
    Ok(out)
}

/// Lists active accounts across tenants for the periodic scheduler using the
/// narrow SECURITY DEFINER helper. Workers immediately enter `TenantTx` per account.
pub async fn list_active_accounts_for_scheduler(
    pool: &PgPool,
) -> Result<Vec<(TenantId, CloudAccountId)>, DbError> {
    let rows = sqlx::query(
        "SELECT tenant_id, cloud_account_id FROM gnom_list_active_accounts_for_scheduler()",
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push((
            TenantId(row.try_get("tenant_id")?),
            CloudAccountId(row.try_get("cloud_account_id")?),
        ));
    }
    Ok(out)
}
