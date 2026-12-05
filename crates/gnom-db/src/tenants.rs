use std::str::FromStr;

use chrono::{DateTime, Utc};
use gnom_core::{Role, Tenant, TenantId, TenantMembership, User, UserId};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::DbError;

pub async fn upsert_user(
    pool: &PgPool,
    oidc_subject: &str,
    email: &str,
    display_name: &str,
) -> Result<User, DbError> {
    let row = sqlx::query(
        "SELECT id, oidc_subject, email, display_name, created_at
         FROM gnom_upsert_user($1, $2, $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(oidc_subject)
    .bind(email)
    .bind(display_name)
    .fetch_one(pool)
    .await?;

    Ok(User {
        id: UserId(row.try_get("id")?),
        oidc_subject: row.try_get("oidc_subject")?,
        email: row.try_get("email")?,
        display_name: row.try_get("display_name")?,
        created_at: row.try_get("created_at")?,
    })
}

pub async fn list_user_tenants(
    pool: &PgPool,
    oidc_subject: &str,
) -> Result<Vec<TenantMembership>, DbError> {
    let rows = sqlx::query(
        "SELECT tenant_id, tenant_slug, tenant_name, user_id, role
         FROM gnom_list_user_tenants($1)",
    )
    .bind(oidc_subject)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let role_str: String = row.try_get("role")?;
        out.push(TenantMembership {
            tenant_id: TenantId(row.try_get("tenant_id")?),
            tenant_slug: row.try_get("tenant_slug")?,
            tenant_name: row.try_get("tenant_name")?,
            user_id: UserId(row.try_get("user_id")?),
            role: Role::from_str(&role_str)?,
        });
    }
    Ok(out)
}

pub async fn resolve_membership(
    pool: &PgPool,
    oidc_subject: &str,
    tenant_id: TenantId,
) -> Result<Option<TenantMembership>, DbError> {
    let maybe_row = sqlx::query(
        "SELECT tenant_id, tenant_slug, tenant_name, user_id, role
         FROM gnom_resolve_membership($1, $2)",
    )
    .bind(oidc_subject)
    .bind(tenant_id.0)
    .fetch_optional(pool)
    .await?;

    let Some(row) = maybe_row else {
        return Ok(None);
    };
    let role_str: String = row.try_get("role")?;
    Ok(Some(TenantMembership {
        tenant_id: TenantId(row.try_get("tenant_id")?),
        tenant_slug: row.try_get("tenant_slug")?,
        tenant_name: row.try_get("tenant_name")?,
        user_id: UserId(row.try_get("user_id")?),
        role: Role::from_str(&role_str)?,
    }))
}

pub async fn create_tenant_with_admin(
    pool: &PgPool,
    slug: &str,
    name: &str,
    user_id: UserId,
) -> Result<Tenant, DbError> {
    let tenant_id = Uuid::new_v4();
    let row = sqlx::query(
        "SELECT id, slug, name, created_at
         FROM gnom_create_tenant_with_admin($1, $2, $3, $4)",
    )
    .bind(tenant_id)
    .bind(slug)
    .bind(name)
    .bind(user_id.0)
    .fetch_one(pool)
    .await?;

    let created_at: DateTime<Utc> = row.try_get("created_at")?;
    Ok(Tenant {
        id: TenantId(row.try_get("id")?),
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        created_at,
    })
}

/// Adds or updates a user's RBAC role within the active tenant transaction.
pub async fn upsert_membership(
    tx: &mut crate::TenantTx<'_>,
    user_id: UserId,
    role: Role,
) -> Result<(), DbError> {
    let tenant_id = tx.tenant_id();
    sqlx::query(
        "INSERT INTO tenant_memberships (tenant_id, user_id, role)
         VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(tenant_id.0)
    .bind(user_id.0)
    .bind(role.as_str())
    .execute(tx.conn())
    .await?;
    Ok(())
}
