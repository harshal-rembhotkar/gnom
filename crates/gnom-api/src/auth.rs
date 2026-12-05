use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use gnom_core::{Role, TenantId, User, UserId};
use gnom_db::tenants::{list_user_tenants, resolve_membership, upsert_user};
use jsonwebtoken::jwk::{AlgorithmParameters, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::AppState;

const JWKS_CACHE_TTL: Duration = Duration::from_secs(300);
const JWKS_MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub audience: String,
    pub jwks_uri_override: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DiscoveryDocument {
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
pub struct OidcClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub exp: usize,
    #[serde(default)]
    pub iss: Option<String>,
}

struct CachedJwks {
    jwks_uri: Option<String>,
    set: Option<JwkSet>,
    fetched_at: Option<Instant>,
}

/// Standards-compliant OIDC Discovery + JWKS JWT verifier (Keycloak, Auth0, Clerk, Okta, Cognito).
/// Never bypasses authentication in release builds.
pub struct OidcVerifier {
    config: OidcConfig,
    http: reqwest::Client,
    cache: RwLock<CachedJwks>,
}

impl OidcVerifier {
    pub fn new(config: OidcConfig) -> Result<Self, ApiError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| ApiError::internal())?;

        Ok(Self {
            config,
            http,
            cache: RwLock::new(CachedJwks {
                jwks_uri: None,
                set: None,
                fetched_at: None,
            }),
        })
    }

    async fn fetch_jwks(&self, force: bool) -> Result<JwkSet, ApiError> {
        {
            let guard = self.cache.read().await;
            if let (Some(set), Some(fetched_at)) = (&guard.set, guard.fetched_at) {
                let age = fetched_at.elapsed();
                if (!force && age < JWKS_CACHE_TTL) || (force && age < JWKS_MIN_REFRESH_INTERVAL) {
                    return Ok(set.clone());
                }
            }
        }

        let mut guard = self.cache.write().await;
        if let (Some(set), Some(fetched_at)) = (&guard.set, guard.fetched_at) {
            let age = fetched_at.elapsed();
            if (!force && age < JWKS_CACHE_TTL) || (force && age < JWKS_MIN_REFRESH_INTERVAL) {
                return Ok(set.clone());
            }
        }

        let jwks_uri = if let Some(ref uri) = self.config.jwks_uri_override {
            uri.clone()
        } else if let Some(ref uri) = guard.jwks_uri {
            uri.clone()
        } else {
            let discovery_url = format!(
                "{}/.well-known/openid-configuration",
                self.config.issuer_url.trim_end_matches('/')
            );
            let doc: DiscoveryDocument = self
                .http
                .get(&discovery_url)
                .send()
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, "OIDC discovery request failed");
                    ApiError::unauthorized("OIDC discovery unavailable")
                })?
                .error_for_status()
                .map_err(|e| {
                    tracing::error!(error = %e, "OIDC discovery returned error status");
                    ApiError::unauthorized("OIDC discovery failed")
                })?
                .json()
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, "OIDC discovery invalid JSON");
                    ApiError::unauthorized("invalid OIDC discovery document")
                })?;
            guard.jwks_uri = Some(doc.jwks_uri.clone());
            doc.jwks_uri
        };

        let jwks: JwkSet = self
            .http
            .get(&jwks_uri)
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "JWKS fetch failed");
                ApiError::unauthorized("JWKS endpoint unavailable")
            })?
            .error_for_status()
            .map_err(|e| {
                tracing::error!(error = %e, "JWKS endpoint returned error");
                ApiError::unauthorized("JWKS fetch failed")
            })?
            .json()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "invalid JWKS JSON");
                ApiError::unauthorized("invalid JWKS payload")
            })?;

        guard.set = Some(jwks.clone());
        guard.fetched_at = Some(Instant::now());
        Ok(jwks)
    }

    pub async fn verify_token(&self, token: &str) -> Result<OidcClaims, ApiError> {
        let header =
            decode_header(token).map_err(|_| ApiError::unauthorized("malformed JWT header"))?;

        let alg = match header.alg {
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::ES256
            | Algorithm::ES384 => header.alg,
            _ => {
                return Err(ApiError::unauthorized(
                    "unsupported JWT signing algorithm (RS*/ES* required)",
                ));
            }
        };

        let kid = header.kid.as_deref();
        let mut jwks = self.fetch_jwks(false).await?;
        let jwk = match select_jwk(&jwks, kid) {
            Some(k) => k.clone(),
            None => {
                jwks = self.fetch_jwks(true).await?;
                select_jwk(&jwks, kid)
                    .cloned()
                    .ok_or_else(|| ApiError::unauthorized("signing key not found in JWKS"))?
            }
        };

        let decoding_key = match &jwk.algorithm {
            AlgorithmParameters::RSA(rsa) => DecodingKey::from_rsa_components(&rsa.n, &rsa.e)
                .map_err(|_| ApiError::unauthorized("invalid RSA JWK components"))?,
            AlgorithmParameters::EllipticCurve(ec) => DecodingKey::from_ec_components(&ec.x, &ec.y)
                .map_err(|_| ApiError::unauthorized("invalid EC JWK components"))?,
            _ => {
                return Err(ApiError::unauthorized("unsupported JWK key type"));
            }
        };

        let mut validation = Validation::new(alg);
        validation.set_issuer(&[self.config.issuer_url.trim_end_matches('/')]);
        validation.set_audience(&[self.config.audience.as_str()]);
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.leeway = 30;

        let token_data = decode::<OidcClaims>(token, &decoding_key, &validation)
            .map_err(|_| ApiError::unauthorized("invalid or expired JWT"))?;

        if token_data.claims.sub.trim().is_empty() {
            return Err(ApiError::unauthorized("JWT missing subject claim"));
        }

        Ok(token_data.claims)
    }
}

fn select_jwk<'a>(jwks: &'a JwkSet, kid: Option<&str>) -> Option<&'a jsonwebtoken::jwk::Jwk> {
    if let Some(kid) = kid {
        jwks.find(kid)
    } else if jwks.keys.len() == 1 {
        jwks.keys.first()
    } else {
        None
    }
}

fn extract_bearer_token(parts: &Parts) -> Result<&str, ApiError> {
    let header = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?;

    header
        .strip_prefix("Bearer ")
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| ApiError::unauthorized("Authorization header must be 'Bearer <token>'"))
}

pub fn extract_request_id(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
}

/// Authenticated OIDC identity without requiring an active tenant header (for `/me`, `/tenants`).
#[derive(Debug, Clone)]
pub struct VerifiedIdentity {
    pub user: User,
    pub request_id: Option<String>,
}

impl FromRequestParts<Arc<AppState>> for VerifiedIdentity {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let request_id = extract_request_id(parts);
        let token =
            extract_bearer_token(parts).map_err(|e| e.with_request_id(request_id.clone()))?;
        let claims = state
            .oidc
            .verify_token(token)
            .await
            .map_err(|e| e.with_request_id(request_id.clone()))?;

        let email = claims
            .email
            .clone()
            .or_else(|| claims.preferred_username.clone())
            .unwrap_or_else(|| format!("{}@oidc.local", claims.sub));
        let display_name = claims
            .name
            .clone()
            .or_else(|| claims.preferred_username.clone())
            .unwrap_or_else(|| email.clone());

        let user = upsert_user(&state.db_pool, &claims.sub, &email, &display_name)
            .await
            .map_err(|e| ApiError::from(e).with_request_id(request_id.clone()))?;

        Ok(Self { user, request_id })
    }
}

/// Authenticated & tenant-authorized request context carrying verified RBAC role.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user_id: UserId,
    pub tenant_id: TenantId,
    pub role: Role,
    pub email: String,
    pub request_id: Option<String>,
}

impl AuthContext {
    pub fn require(&self, allowed: bool, capability: &str) -> Result<(), ApiError> {
        if allowed {
            Ok(())
        } else {
            Err(ApiError::forbidden(format!(
                "role '{}' lacks permission for {capability}",
                self.role
            ))
            .with_request_id(self.request_id.clone()))
        }
    }
}

impl FromRequestParts<Arc<AppState>> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let identity = VerifiedIdentity::from_request_parts(parts, state).await?;
        let request_id = identity.request_id.clone();

        let requested_tenant = parts
            .headers
            .get("x-tenant-id")
            .and_then(|v| v.to_str().ok())
            .map(|raw| {
                Uuid::parse_str(raw.trim()).map(TenantId).map_err(|_| {
                    ApiError::bad_request("invalid X-Tenant-Id UUID header")
                        .with_request_id(request_id.clone())
                })
            })
            .transpose()?;

        let membership = if let Some(tid) = requested_tenant {
            resolve_membership(&state.db_pool, &identity.user.oidc_subject, tid)
                .await
                .map_err(|e| ApiError::from(e).with_request_id(request_id.clone()))?
                .ok_or_else(|| {
                    ApiError::forbidden("not a member of the requested tenant")
                        .with_request_id(request_id.clone())
                })?
        } else {
            let memberships = list_user_tenants(&state.db_pool, &identity.user.oidc_subject)
                .await
                .map_err(|e| ApiError::from(e).with_request_id(request_id.clone()))?;
            match memberships.as_slice() {
                [only] => only.clone(),
                [] => {
                    return Err(ApiError::forbidden(
                        "user belongs to no organization; create one via POST /api/v1/tenants",
                    )
                    .with_request_id(request_id));
                }
                _ => {
                    return Err(ApiError::bad_request(
                        "X-Tenant-Id header is required when belonging to multiple organizations",
                    )
                    .with_request_id(request_id));
                }
            }
        };

        Ok(Self {
            user_id: identity.user.id,
            tenant_id: membership.tenant_id,
            role: membership.role,
            email: identity.user.email,
            request_id,
        })
    }
}
