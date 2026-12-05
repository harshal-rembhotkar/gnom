use std::fmt;
use std::net::SocketAddr;

use gnom_core::DomainError;
use gnom_core::validation::validate_aws_account_id;
use secrecy::{ExposeSecret, SecretString};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEnv {
    Development,
    Staging,
    Production,
}

impl AppEnv {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" | "local" => Ok(Self::Development),
            "staging" | "stage" => Ok(Self::Staging),
            "production" | "prod" => Ok(Self::Production),
            other => Err(DomainError::validation(format!(
                "invalid GNOM_ENV '{other}'; expected development, staging, or production"
            ))),
        }
    }

    pub fn is_production(&self) -> bool {
        matches!(self, Self::Production)
    }
}

/// 12-factor typed runtime configuration. Sensitive connection strings use `SecretString`
/// and are redacted in `Debug` output.
#[derive(Clone)]
pub struct AppConfig {
    pub env: AppEnv,
    pub database_url: SecretString,
    pub migration_database_url: Option<SecretString>,
    pub api_bind: SocketAddr,
    pub metrics_bind: SocketAddr,
    pub oidc_issuer_url: String,
    pub oidc_audience: String,
    pub oidc_jwks_uri: Option<String>,
    pub cors_allowed_origins: Vec<String>,
    pub aws_host_account_id: String,
    pub aws_region: String,
    pub otel_exporter_otlp_endpoint: Option<String>,
    pub worker_concurrency: usize,
    pub worker_lease_seconds: i32,
    pub max_concurrent_sync_jobs_per_tenant: i64,
    pub daily_ce_quota_per_account: i32,
    pub rate_limit_period_ms: u64,
    pub rate_limit_burst: u32,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("env", &self.env)
            .field("database_url", &"[REDACTED]")
            .field(
                "migration_database_url",
                &self.migration_database_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field("api_bind", &self.api_bind)
            .field("metrics_bind", &self.metrics_bind)
            .field("oidc_issuer_url", &self.oidc_issuer_url)
            .field("oidc_audience", &self.oidc_audience)
            .field("oidc_jwks_uri", &self.oidc_jwks_uri)
            .field("cors_allowed_origins", &self.cors_allowed_origins)
            .field("aws_host_account_id", &self.aws_host_account_id)
            .field("aws_region", &self.aws_region)
            .field(
                "otel_exporter_otlp_endpoint",
                &self.otel_exporter_otlp_endpoint,
            )
            .field("worker_concurrency", &self.worker_concurrency)
            .field("worker_lease_seconds", &self.worker_lease_seconds)
            .field(
                "max_concurrent_sync_jobs_per_tenant",
                &self.max_concurrent_sync_jobs_per_tenant,
            )
            .field(
                "daily_ce_quota_per_account",
                &self.daily_ce_quota_per_account,
            )
            .field("rate_limit_period_ms", &self.rate_limit_period_ms)
            .field("rate_limit_burst", &self.rate_limit_burst)
            .finish()
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn contains_placeholder_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("changeme")
        || lower.contains("dev_password")
        || lower.contains("postgres:postgres@")
        || lower.contains("gnom_app_dev_password")
}

impl AppConfig {
    pub fn from_env() -> Result<Self, DomainError> {
        let env = AppEnv::parse(&env_or("GNOM_ENV", "development"))?;
        let database_url = SecretString::from(
            env_opt("DATABASE_URL")
                .ok_or_else(|| DomainError::validation("DATABASE_URL is required"))?,
        );
        let migration_database_url = env_opt("MIGRATION_DATABASE_URL").map(SecretString::from);

        let api_bind: SocketAddr = env_or("GNOM_API_BIND", "0.0.0.0:8080")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_API_BIND socket address"))?;
        let metrics_bind: SocketAddr = env_or("GNOM_METRICS_BIND", "127.0.0.1:9090")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_METRICS_BIND socket address"))?;

        let oidc_issuer_url = env_or("GNOM_OIDC_ISSUER_URL", "http://localhost:8081/realms/gnom");
        let oidc_audience = env_or("GNOM_OIDC_AUDIENCE", "gnom-api");
        let oidc_jwks_uri = env_opt("GNOM_OIDC_JWKS_URI");

        let cors_allowed_origins = env_or("GNOM_CORS_ALLOWED_ORIGINS", "http://localhost:3000")
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let aws_host_account_id = env_or("GNOM_AWS_HOST_ACCOUNT_ID", "000000000000");
        let aws_region = env_or("GNOM_AWS_REGION", "us-east-1");
        let otel_exporter_otlp_endpoint = env_opt("GNOM_OTEL_EXPORTER_OTLP_ENDPOINT");

        let worker_concurrency: usize = env_or("GNOM_WORKER_CONCURRENCY", "4")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_WORKER_CONCURRENCY"))?;
        let worker_lease_seconds: i32 = env_or("GNOM_WORKER_LEASE_SECONDS", "90")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_WORKER_LEASE_SECONDS"))?;
        let max_concurrent_sync_jobs_per_tenant: i64 =
            env_or("GNOM_MAX_CONCURRENT_SYNC_JOBS_PER_TENANT", "5")
                .parse()
                .map_err(|_| {
                    DomainError::validation("invalid GNOM_MAX_CONCURRENT_SYNC_JOBS_PER_TENANT")
                })?;
        let daily_ce_quota_per_account: i32 = env_or("GNOM_DAILY_CE_QUOTA_PER_ACCOUNT", "200")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_DAILY_CE_QUOTA_PER_ACCOUNT"))?;
        let rate_limit_period_ms: u64 = env_or("GNOM_RATE_LIMIT_PERIOD_MS", "100")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_RATE_LIMIT_PERIOD_MS"))?;
        let rate_limit_burst: u32 = env_or("GNOM_RATE_LIMIT_BURST", "40")
            .parse()
            .map_err(|_| DomainError::validation("invalid GNOM_RATE_LIMIT_BURST"))?;

        let cfg = Self {
            env,
            database_url,
            migration_database_url,
            api_bind,
            metrics_bind,
            oidc_issuer_url,
            oidc_audience,
            oidc_jwks_uri,
            cors_allowed_origins,
            aws_host_account_id,
            aws_region,
            otel_exporter_otlp_endpoint,
            worker_concurrency,
            worker_lease_seconds,
            max_concurrent_sync_jobs_per_tenant,
            daily_ce_quota_per_account,
            rate_limit_period_ms,
            rate_limit_burst,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Fail-fast validation enforcing production security invariants.
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_aws_account_id(&self.aws_host_account_id)?;

        if self.oidc_audience.trim().is_empty() {
            return Err(DomainError::validation(
                "GNOM_OIDC_AUDIENCE must not be empty",
            ));
        }
        if self.worker_concurrency == 0 || self.worker_lease_seconds < 15 {
            return Err(DomainError::validation(
                "worker_concurrency must be >= 1 and worker_lease_seconds >= 15",
            ));
        }

        if self.env.is_production() {
            if !self.oidc_issuer_url.starts_with("https://") {
                return Err(DomainError::validation(
                    "GNOM_OIDC_ISSUER_URL must use https:// in production",
                ));
            }
            if let Some(ref jwks) = self.oidc_jwks_uri
                && !jwks.starts_with("https://")
            {
                return Err(DomainError::validation(
                    "GNOM_OIDC_JWKS_URI must use https:// in production",
                ));
            }

            let db_url = self.database_url.expose_secret();
            if db_url.to_ascii_lowercase().contains("sslmode=disable") {
                return Err(DomainError::validation(
                    "DATABASE_URL must not use sslmode=disable in production",
                ));
            }
            if contains_placeholder_secret(db_url) {
                return Err(DomainError::validation(
                    "DATABASE_URL contains a development placeholder credential in production",
                ));
            }
            if let Some(ref mig) = self.migration_database_url {
                let mig_str = mig.expose_secret();
                if mig_str.to_ascii_lowercase().contains("sslmode=disable")
                    || contains_placeholder_secret(mig_str)
                {
                    return Err(DomainError::validation(
                        "MIGRATION_DATABASE_URL is insecure for production",
                    ));
                }
            }
            if self.aws_host_account_id == "000000000000" {
                return Err(DomainError::validation(
                    "GNOM_AWS_HOST_ACCOUNT_ID must be a real 12-digit AWS account ID in production",
                ));
            }
            if self.cors_allowed_origins.iter().any(|o| o == "*") {
                return Err(DomainError::validation(
                    "GNOM_CORS_ALLOWED_ORIGINS must not contain '*' in production",
                ));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_prod_config() -> AppConfig {
        AppConfig {
            env: AppEnv::Production,
            database_url: SecretString::from(
                "postgres://gnom_app:StrongProdSecret99!@db.internal:5432/gnom?sslmode=verify-full"
                    .to_owned(),
            ),
            migration_database_url: None,
            api_bind: "0.0.0.0:8080".parse().expect("addr"),
            metrics_bind: "127.0.0.1:9090".parse().expect("addr"),
            oidc_issuer_url: "https://auth.example.com/realms/gnom".to_owned(),
            oidc_audience: "gnom-api".to_owned(),
            oidc_jwks_uri: None,
            cors_allowed_origins: vec!["https://app.example.com".to_owned()],
            aws_host_account_id: "123456789012".to_owned(),
            aws_region: "us-east-1".to_owned(),
            otel_exporter_otlp_endpoint: None,
            worker_concurrency: 4,
            worker_lease_seconds: 90,
            max_concurrent_sync_jobs_per_tenant: 5,
            daily_ce_quota_per_account: 200,
            rate_limit_period_ms: 100,
            rate_limit_burst: 40,
        }
    }

    #[test]
    fn debug_redacts_secret_database_urls() {
        let cfg = sample_prod_config();
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains("StrongProdSecret99!"));
        assert!(debug_str.contains("[REDACTED]"));
    }

    #[test]
    fn production_rejects_insecure_settings() {
        let valid = sample_prod_config();
        assert!(valid.validate().is_ok());

        let mut http_oidc = sample_prod_config();
        http_oidc.oidc_issuer_url = "http://localhost:8081/realms/gnom".to_owned();
        assert!(http_oidc.validate().is_err());

        let mut no_tls = sample_prod_config();
        no_tls.database_url = SecretString::from(
            "postgres://gnom_app:StrongSecret@db:5432/gnom?sslmode=disable".to_owned(),
        );
        assert!(no_tls.validate().is_err());

        let mut placeholder = sample_prod_config();
        placeholder.database_url = SecretString::from(
            "postgres://gnom_app:changeme@db:5432/gnom?sslmode=require".to_owned(),
        );
        assert!(placeholder.validate().is_err());

        let mut zero_aws = sample_prod_config();
        zero_aws.aws_host_account_id = "000000000000".to_owned();
        assert!(zero_aws.validate().is_err());
    }
}
