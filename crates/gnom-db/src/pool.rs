use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::error::DbError;

#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_connections: 20,
            min_connections: 2,
            acquire_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(300),
        }
    }
}

/// Connects a SQLx PostgreSQL connection pool using rustls.
pub async fn connect_pool(database_url: &str, config: &PoolConfig) -> Result<PgPool, DbError> {
    let pool = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .min_connections(config.min_connections)
        .acquire_timeout(config.acquire_timeout)
        .idle_timeout(Some(config.idle_timeout))
        .test_before_acquire(true)
        .connect(database_url)
        .await?;
    Ok(pool)
}

/// Runs embedded SQLx migrations. Must be invoked with the privileged migrator connection.
pub async fn run_migrations(admin_pool: &PgPool) -> Result<(), DbError> {
    sqlx::migrate!("./migrations").run(admin_pool).await?;
    Ok(())
}

/// Ensures monthly partitions exist on `cost_daily_facts` across `[start_month, end_month]`.
pub async fn ensure_monthly_partitions(
    pool: &PgPool,
    start_month: chrono::NaiveDate,
    end_month: chrono::NaiveDate,
) -> Result<i32, DbError> {
    let created: i32 = sqlx::query_scalar("SELECT ensure_cost_daily_facts_partitions($1, $2)")
        .bind(start_month)
        .bind(end_month)
        .fetch_one(pool)
        .await?;
    Ok(created)
}
