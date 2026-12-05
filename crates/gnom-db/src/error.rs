use gnom_core::DomainError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    #[error("domain error: {0}")]
    Domain(#[from] DomainError),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("not found: {0}")]
    NotFound(String),
}

impl From<DbError> for DomainError {
    fn from(value: DbError) -> Self {
        match value {
            DbError::Domain(e) => e,
            DbError::Conflict(msg) => DomainError::Conflict(msg),
            DbError::NotFound(msg) => DomainError::NotFound(msg),
            DbError::Sqlx(err) => {
                if let sqlx::Error::Database(ref db_err) = err
                    && db_err.code().as_deref() == Some("23505")
                {
                    return DomainError::Conflict("resource already exists".to_owned());
                }
                DomainError::Internal(format!("database error: {err}"))
            }
            DbError::Migrate(err) => DomainError::Internal(format!("migration error: {err}")),
        }
    }
}
