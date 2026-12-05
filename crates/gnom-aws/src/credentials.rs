use std::num::NonZeroUsize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aws_config::BehaviorVersion;
use aws_config::sts::AssumeRoleProvider;
use aws_credential_types::Credentials;
use aws_credential_types::provider::SharedCredentialsProvider;
use aws_types::SdkConfig;
use aws_types::region::Region;
use gnom_core::{DomainError, validation::validate_aws_role_arn};
use lru::LruCache;

const CREDENTIAL_CACHE_CAPACITY: usize = 256;
const CREDENTIAL_CACHE_TTL: Duration = Duration::from_secs(45 * 60);

/// Optional endpoint overrides used exclusively in local/wiremock testing.
#[derive(Debug, Clone, Default)]
pub struct AwsEndpointOverrides {
    pub sts_endpoint: Option<String>,
    pub cost_explorer_endpoint: Option<String>,
    pub organizations_endpoint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    role_arn: String,
    external_id: String,
}

struct CachedConfig {
    sdk_config: SdkConfig,
    expires_at: Instant,
}

/// Manages bounded in-memory cross-account STS `AssumeRole` SDK configurations.
/// Temporary STS credentials are never persisted to PostgreSQL or disk.
pub struct AwsClientFactory {
    base_config: SdkConfig,
    endpoints: AwsEndpointOverrides,
    cache: Mutex<LruCache<CacheKey, CachedConfig>>,
}

impl std::fmt::Debug for AwsClientFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsClientFactory")
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl AwsClientFactory {
    /// Initializes a production `AwsClientFactory` inheriting host IAM identity
    /// (IRSA / EKS Pod Identity / ECS Task Role / EC2 IMDS).
    pub async fn from_env() -> Self {
        let base_config = aws_config::defaults(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .load()
            .await;
        Self::new(base_config, AwsEndpointOverrides::default())
    }

    /// Initializes a factory with explicit endpoint overrides and static dummy base creds
    /// for wiremock HTTP integration tests.
    pub async fn with_test_endpoints(endpoints: AwsEndpointOverrides) -> Self {
        let mut loader = aws_config::defaults(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new(
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                None,
                None,
                "gnom-wiremock-base",
            ));
        if let Some(ref sts_ep) = endpoints.sts_endpoint {
            loader = loader.endpoint_url(sts_ep);
        }
        let base_config = loader.load().await;
        Self::new(base_config, endpoints)
    }

    pub fn new(base_config: SdkConfig, endpoints: AwsEndpointOverrides) -> Self {
        let cap = NonZeroUsize::new(CREDENTIAL_CACHE_CAPACITY).unwrap_or(NonZeroUsize::MIN);
        Self {
            base_config,
            endpoints,
            cache: Mutex::new(LruCache::new(cap)),
        }
    }

    /// Assumes a customer read-only IAM role using mandatory `ExternalId`.
    pub async fn assumed_config(
        &self,
        role_arn: &str,
        external_id: &str,
    ) -> Result<SdkConfig, DomainError> {
        validate_aws_role_arn(role_arn)?;
        if external_id.trim().len() < 16 {
            return Err(DomainError::validation(
                "external_id must be at least 16 characters to prevent confused deputy attacks",
            ));
        }

        let key = CacheKey {
            role_arn: role_arn.to_owned(),
            external_id: external_id.to_owned(),
        };

        if let Ok(mut guard) = self.cache.lock()
            && let Some(entry) = guard.get(&key)
            && entry.expires_at > Instant::now()
        {
            return Ok(entry.sdk_config.clone());
        }

        let provider = AssumeRoleProvider::builder(role_arn)
            .session_name("gnom-readonly")
            .external_id(external_id)
            .region(Region::new("us-east-1"))
            .configure(&self.base_config)
            .build()
            .await;

        let assumed = self
            .base_config
            .to_builder()
            .credentials_provider(SharedCredentialsProvider::new(provider))
            .region(Region::new("us-east-1"))
            .build();

        if let Ok(mut guard) = self.cache.lock() {
            guard.put(
                key,
                CachedConfig {
                    sdk_config: assumed.clone(),
                    expires_at: Instant::now() + CREDENTIAL_CACHE_TTL,
                },
            );
        }

        Ok(assumed)
    }

    pub fn invalidate(&self, role_arn: &str, external_id: &str) {
        let key = CacheKey {
            role_arn: role_arn.to_owned(),
            external_id: external_id.to_owned(),
        };
        if let Ok(mut guard) = self.cache.lock() {
            guard.pop(&key);
        }
    }

    pub async fn sts_client(
        &self,
        role_arn: &str,
        external_id: &str,
    ) -> Result<aws_sdk_sts::Client, DomainError> {
        let cfg = self.assumed_config(role_arn, external_id).await?;
        let mut builder = aws_sdk_sts::config::Builder::from(&cfg);
        if let Some(ref ep) = self.endpoints.sts_endpoint {
            builder = builder.endpoint_url(ep);
        }
        Ok(aws_sdk_sts::Client::from_conf(builder.build()))
    }

    pub async fn cost_explorer_client(
        &self,
        role_arn: &str,
        external_id: &str,
    ) -> Result<aws_sdk_costexplorer::Client, DomainError> {
        let cfg = self.assumed_config(role_arn, external_id).await?;
        let mut builder = aws_sdk_costexplorer::config::Builder::from(&cfg);
        if let Some(ref ep) = self.endpoints.cost_explorer_endpoint {
            builder = builder.endpoint_url(ep);
        }
        Ok(aws_sdk_costexplorer::Client::from_conf(builder.build()))
    }

    pub async fn organizations_client(
        &self,
        role_arn: &str,
        external_id: &str,
    ) -> Result<aws_sdk_organizations::Client, DomainError> {
        let cfg = self.assumed_config(role_arn, external_id).await?;
        let mut builder = aws_sdk_organizations::config::Builder::from(&cfg);
        if let Some(ref ep) = self.endpoints.organizations_endpoint {
            builder = builder.endpoint_url(ep);
        }
        Ok(aws_sdk_organizations::Client::from_conf(builder.build()))
    }
}

/// Classifies AWS SDK error text into non-transient auth errors, retryable throttling, or external errors.
pub fn classify_aws_error(service: &str, err_display: &str) -> DomainError {
    let lower = err_display.to_ascii_lowercase();
    if lower.contains("accessdenied")
        || lower.contains("access denied")
        || lower.contains("not authorized")
        || lower.contains("invalidclienttokenid")
        || lower.contains("expiredtoken")
        || lower.contains("malformedpolicydocument")
        || lower.contains("unauthorizedoperation")
    {
        DomainError::AwsAuthFailed(format!("{service}: {err_display}"))
    } else if lower.contains("throttl")
        || lower.contains("limitexceeded")
        || lower.contains("toomanyrequests")
        || lower.contains("slowdown")
        || lower.contains("429")
    {
        metrics::counter!("gnom_aws_throttled_requests_total", "service" => service.to_owned())
            .increment(1);
        DomainError::AwsThrottled(format!("{service}: {err_display}"))
    } else {
        DomainError::ExternalService(format!("{service}: {err_display}"))
    }
}
