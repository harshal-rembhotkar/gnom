#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

//! PostgreSQL persistence, FORCE Row-Level Security transaction scoping,
//! declarative monthly billing partitions, and durable `SKIP LOCKED` job queue.

pub mod accounts;
pub mod audit;
pub mod costs;
pub mod error;
pub mod idempotency;
pub mod ingestion;
pub mod jobs;
pub mod pool;
pub mod quotas;
pub mod tenant_tx;
pub mod tenants;

pub use error::DbError;
pub use pool::{PoolConfig, connect_pool, run_migrations};
pub use tenant_tx::TenantTx;
