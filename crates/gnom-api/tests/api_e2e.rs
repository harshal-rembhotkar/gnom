use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{NaiveDate, Utc};
use gnom_api::{
    AppState, OidcConfig, OidcVerifier, RateLimitConfig, build_api_router, build_metrics_router,
    build_openapi,
};
use gnom_core::traits::AccountVerifier;
use gnom_core::{
    CloudAccount, CloudAccountId, CloudProvider, CostDailyFact, CostSliceType, CostSourceType,
    CurrencyCode, DomainError, IngestionRunId, LinkedAccount, PermissionProbeResult, Role,
    TenantId,
};
use gnom_cost::CostService;
use gnom_db::costs::upsert_cost_daily_facts;
use gnom_db::jobs::{EnqueueJob, claim_next_job, enqueue_job, mark_failed};
use gnom_db::tenants::{upsert_membership, upsert_user};
use gnom_db::{PoolConfig, TenantTx, connect_pool, run_migrations};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use metrics_exporter_prometheus::PrometheusBuilder;
use postgresql_embedded::{PostgreSQL, Settings, VersionReq};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tokio::sync::OnceCell;
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct EmbeddedServerGuard {
    admin_url: String,
    _embedded: Option<PostgreSQL>,
}

static SHARED_PG: OnceCell<Arc<EmbeddedServerGuard>> = OnceCell::const_new();

async fn shared_server() -> Arc<EmbeddedServerGuard> {
    SHARED_PG
        .get_or_init(|| async {
            if let Ok(admin_url) = std::env::var("GNOM_TEST_ADMIN_DATABASE_URL") {
                return Arc::new(EmbeddedServerGuard {
                    admin_url,
                    _embedded: None,
                });
            }

            let cache_dir =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-embedded-cache");
            let data_dir = std::env::temp_dir().join(format!("gnom-api-pg-{}", Uuid::new_v4()));

            let mut settings = Settings {
                version: VersionReq::parse("=17.4.0").expect("valid pg version"),
                installation_dir: cache_dir.clone(),
                data_dir,
                temporary: true,
                ..Settings::default()
            };
            settings.password = "postgres".to_owned();

            let mut pg = PostgreSQL::new(settings);
            if let Err(err) = pg.setup().await {
                let compat_link = cache_dir.join("17.4.0/lib/libxml2.so.2");
                let system_libxml = PathBuf::from("/usr/lib/x86_64-linux-gnu/libxml2.so.16");
                if err.to_string().contains("libxml2.so.2")
                    && !compat_link.exists()
                    && system_libxml.exists()
                {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&system_libxml, &compat_link);
                    pg.setup().await.expect("setup pg after libxml2 compat");
                } else {
                    panic!("setup embedded pg: {err:?}");
                }
            }
            pg.start().await.expect("start embedded pg");

            let admin_url = pg.settings().url("postgres");
            Arc::new(EmbeddedServerGuard {
                admin_url,
                _embedded: Some(pg),
            })
        })
        .await
        .clone()
}

fn replace_db_and_creds(base_url: &str, db_name: &str, user: Option<(&str, &str)>) -> String {
    let mut parsed = Url::parse(base_url).expect("valid postgres url");
    parsed.set_path(&format!("/{db_name}"));
    if let Some((u, p)) = user {
        parsed.set_username(u).expect("set user");
        parsed.set_password(Some(p)).expect("set password");
    }
    parsed.to_string()
}

async fn setup_app_pool() -> PgPool {
    let server = shared_server().await;
    let db_name = format!("gnom_api_test_{}", Uuid::new_v4().simple());

    let root = connect_pool(&server.admin_url, &PoolConfig::default())
        .await
        .expect("root connect");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&root)
        .await
        .expect("create test db");
    root.close().await;

    let admin_url = replace_db_and_creds(&server.admin_url, &db_name, None);
    let admin = connect_pool(&admin_url, &PoolConfig::default())
        .await
        .expect("admin connect");
    run_migrations(&admin).await.expect("run migrations");
    let role_row =
        sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = 'gnom_app'")
            .fetch_one(&admin)
            .await
            .expect("gnom_app exists");
    assert!(!role_row.try_get::<bool, _>("rolsuper").expect("rolsuper"));
    assert!(
        !role_row
            .try_get::<bool, _>("rolbypassrls")
            .expect("rolbypassrls")
    );
    admin.close().await;

    let app_url = replace_db_and_creds(
        &server.admin_url,
        &db_name,
        Some(("gnom_app", "gnom_app_dev_password")),
    );
    connect_pool(&app_url, &PoolConfig::default())
        .await
        .expect("connect as gnom_app")
}

struct EphemeralRsaKey {
    kid: String,
    private_pem: Vec<u8>,
    n_b64: String,
    e_b64: String,
}

impl EphemeralRsaKey {
    fn generate(kid: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gnom-rsa-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp rsa dir");
        let pem_path = dir.join("key.pem");

        let status = Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&pem_path)
            .status()
            .expect("invoke openssl genpkey");
        assert!(status.success(), "openssl genpkey failed");

        let private_pem = std::fs::read(&pem_path).expect("read private pem");

        let mod_out = Command::new("openssl")
            .args(["rsa", "-in"])
            .arg(&pem_path)
            .args(["-modulus", "-noout"])
            .output()
            .expect("openssl modulus");
        assert!(mod_out.status.success(), "openssl modulus failed");
        let mod_str = String::from_utf8(mod_out.stdout).expect("utf8 modulus");
        let hex_mod = mod_str
            .trim()
            .strip_prefix("Modulus=")
            .expect("Modulus= prefix");
        let mod_bytes = hex::decode(hex_mod).expect("decode hex modulus");
        let n_b64 = URL_SAFE_NO_PAD.encode(mod_bytes);

        // Standard RSA public exponent 65537 (0x010001)
        let e_b64 = URL_SAFE_NO_PAD.encode([0x01u8, 0x00, 0x01]);
        let _ = std::fs::remove_dir_all(&dir);

        Self {
            kid: kid.to_owned(),
            private_pem,
            n_b64,
            e_b64,
        }
    }

    fn jwks_json(&self) -> Value {
        json!({
            "keys": [{
                "kty": "RSA",
                "kid": self.kid,
                "use": "sig",
                "alg": "RS256",
                "n": self.n_b64,
                "e": self.e_b64
            }]
        })
    }

    fn sign_token(&self, iss: &str, aud: &str, sub: &str, email: &str, exp: usize) -> String {
        #[derive(Serialize)]
        struct Claims<'a> {
            iss: &'a str,
            aud: &'a str,
            sub: &'a str,
            email: &'a str,
            name: &'a str,
            exp: usize,
        }
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.kid.clone());
        let key = EncodingKey::from_rsa_pem(&self.private_pem).expect("valid rsa pem");
        encode(
            &header,
            &Claims {
                iss,
                aud,
                sub,
                email,
                name: email,
                exp,
            },
            &key,
        )
        .expect("sign jwt")
    }
}

struct StubAwsVerifier;

impl AccountVerifier for StubAwsVerifier {
    fn verify_connection<'a>(
        &'a self,
        role_arn: &'a str,
        external_id: &'a str,
    ) -> gnom_core::traits::BoxFuture<'a, Result<PermissionProbeResult, DomainError>> {
        let role_arn = role_arn.to_owned();
        let external_id = external_id.to_owned();
        Box::pin(async move {
            assert!(
                external_id.starts_with("gnom-ext-"),
                "ExternalId must always be propagated"
            );
            let account_id = gnom_core::validation::validate_aws_role_arn(&role_arn)?;
            Ok(PermissionProbeResult {
                caller_arn: format!("arn:aws:sts::{account_id}:assumed-role/gnom-ro/session"),
                aws_account_id: account_id,
                has_cost_explorer: true,
                has_organizations: true,
                warnings: Vec::new(),
            })
        })
    }

    fn discover_linked_accounts<'a>(
        &'a self,
        account: &'a CloudAccount,
    ) -> gnom_core::traits::BoxFuture<'a, Result<Vec<LinkedAccount>, DomainError>> {
        let tenant_id = account.tenant_id;
        let account_id = account.id;
        let sub_id = account.external_account_id.clone();
        Box::pin(async move {
            Ok(vec![LinkedAccount {
                tenant_id,
                cloud_account_id: account_id,
                sub_account_id: sub_id,
                account_name: "Production Payer".to_owned(),
                account_email: Some("aws-prod@example.com".to_owned()),
                status: "ACTIVE".to_owned(),
                discovered_at: Utc::now(),
            }])
        })
    }
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).expect("parse json body")
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8(bytes.to_vec()).expect("utf8 body")
}

#[tokio::test]
async fn api_end_to_end_auth_rbac_rls_idempotency_costs_rate_limit_and_openapi() {
    // 1. Validate OpenAPI generation offline.
    let openapi = build_openapi();
    let spec_json = serde_json::to_value(&openapi).expect("serialize openapi");
    let paths = spec_json["paths"].as_object().expect("openapi paths");
    assert!(paths.contains_key("/healthz"));
    assert!(paths.contains_key("/readyz"));
    assert!(paths.contains_key("/api/v1/me"));
    assert!(paths.contains_key("/api/v1/tenants"));
    assert!(paths.contains_key("/api/v1/accounts/onboarding-intent"));
    assert!(paths.contains_key("/api/v1/accounts"));
    assert!(paths.contains_key("/api/v1/costs/summary"));
    assert!(paths.contains_key("/api/v1/costs/export.csv"));
    assert!(paths.contains_key("/api/v1/jobs/dead-letter"));
    assert!(spec_json["components"]["securitySchemes"]["bearer_auth"].is_object());

    // 2. Boot real PG 17 (gnom_app) + wiremock OIDC discovery & JWKS.
    let pool = setup_app_pool().await;
    let oidc_server = MockServer::start().await;
    let issuer = format!("{}/realms/gnom", oidc_server.uri());
    let jwks_url = format!(
        "{}/realms/gnom/protocol/openid-connect/certs",
        oidc_server.uri()
    );
    let rsa_key = EphemeralRsaKey::generate("gnom-test-kid-1");
    let rogue_key = EphemeralRsaKey::generate("gnom-test-kid-1");

    Mock::given(method("GET"))
        .and(path("/realms/gnom/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "jwks_uri": jwks_url
        })))
        .mount(&oidc_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/realms/gnom/protocol/openid-connect/certs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(rsa_key.jwks_json()))
        .mount(&oidc_server)
        .await;

    let prom_handle = PrometheusBuilder::new().build_recorder().handle();

    let state = Arc::new(AppState {
        db_pool: pool.clone(),
        cost_service: CostService::new(pool.clone()),
        aws_verifier: Arc::new(StubAwsVerifier),
        oidc: Arc::new(
            OidcVerifier::new(OidcConfig {
                issuer_url: issuer.clone(),
                audience: "gnom-api".to_owned(),
                jwks_uri_override: None,
            })
            .expect("oidc verifier"),
        ),
        host_aws_account_id: "111122223333".to_owned(),
        max_concurrent_sync_jobs_per_tenant: 5,
        daily_ce_quota_per_account: 200,
        prometheus: Some(prom_handle),
    });

    let app = build_api_router(
        state.clone(),
        &["http://localhost:3000".to_owned()],
        RateLimitConfig {
            period_ms: 10,
            burst_size: 200,
        },
    );
    let metrics_app = build_metrics_router(state.clone());

    // 3. Health, readiness, and metrics endpoints.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("healthz");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key("x-request-id"));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("readyz");
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = metrics_app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("metrics");
    assert_eq!(resp.status(), StatusCode::OK);

    let future_exp = (Utc::now().timestamp() + 3600) as usize;
    let past_exp = (Utc::now().timestamp() - 3600) as usize;

    // 4. AuthN negative tests (missing, expired, wrong audience, bad signature -> RFC 7807 401).
    let missing_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/me")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("missing auth");
    assert_eq!(missing_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        missing_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );

    let expired_jwt =
        rsa_key.sign_token(&issuer, "gnom-api", "sub-a", "admin-a@gnom.local", past_exp);
    let wrong_aud_jwt = rsa_key.sign_token(
        &issuer,
        "other-api",
        "sub-a",
        "admin-a@gnom.local",
        future_exp,
    );
    let bad_sig_jwt = rogue_key.sign_token(
        &issuer,
        "gnom-api",
        "sub-a",
        "admin-a@gnom.local",
        future_exp,
    );

    for bad_token in [expired_jwt, wrong_aud_jwt, bad_sig_jwt] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/me")
                    .header("authorization", format!("Bearer {bad_token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("bad jwt");
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            r.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/problem+json")
        );
    }

    // 5. Valid OIDC users create Tenant A and Tenant B.
    let admin_a_jwt = rsa_key.sign_token(
        &issuer,
        "gnom-api",
        "sub-admin-a",
        "admin-a@gnom.local",
        future_exp,
    );
    let admin_b_jwt = rsa_key.sign_token(
        &issuer,
        "gnom-api",
        "sub-admin-b",
        "admin-b@gnom.local",
        future_exp,
    );
    let viewer_a_jwt = rsa_key.sign_token(
        &issuer,
        "gnom-api",
        "sub-viewer-a",
        "viewer-a@gnom.local",
        future_exp,
    );

    let create_a = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/tenants")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"slug": "acme-alpha", "name": "Acme Alpha"}).to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("create tenant a");
    assert_eq!(create_a.status(), StatusCode::CREATED);
    let tenant_a_json = body_json(create_a).await;
    let tenant_a_id: TenantId =
        TenantId(Uuid::parse_str(tenant_a_json["id"].as_str().expect("id")).expect("uuid"));

    let create_b = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/tenants")
                .header("authorization", format!("Bearer {admin_b_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"slug": "beta-corp", "name": "Beta Corp"}).to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("create tenant b");
    assert_eq!(create_b.status(), StatusCode::CREATED);
    let tenant_b_json = body_json(create_b).await;
    let tenant_b_id: TenantId =
        TenantId(Uuid::parse_str(tenant_b_json["id"].as_str().expect("id")).expect("uuid"));

    // Add viewer user to Tenant A.
    let viewer_user = upsert_user(&pool, "sub-viewer-a", "viewer-a@gnom.local", "Viewer A")
        .await
        .expect("upsert viewer");
    {
        let mut tx = TenantTx::begin(&pool, tenant_a_id).await.expect("tx");
        upsert_membership(&mut tx, viewer_user.id, Role::Viewer)
            .await
            .expect("membership");
        tx.commit().await.expect("commit");
    }

    // 6. RBAC enforcement: viewer cannot create onboarding intent or inspect DLQ.
    let viewer_intent = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/accounts/onboarding-intent")
                .header("authorization", format!("Bearer {viewer_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("viewer intent");
    assert_eq!(viewer_intent.status(), StatusCode::FORBIDDEN);

    let viewer_dlq = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/jobs/dead-letter")
                .header("authorization", format!("Bearer {viewer_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("viewer dlq");
    assert_eq!(viewer_dlq.status(), StatusCode::FORBIDDEN);

    // 7. Onboarding intent + idempotent AWS account connect + conflict test.
    let intent_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/accounts/onboarding-intent")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("create intent");
    assert_eq!(intent_resp.status(), StatusCode::CREATED);
    let intent_body = body_json(intent_resp).await;
    let intent_id = intent_body["intent_id"].as_str().expect("intent_id");
    assert!(
        intent_body["templates"]["terraform_hcl"]
            .as_str()
            .expect("tf")
            .contains("111122223333")
    );

    let connect_payload = json!({
        "intent_id": intent_id,
        "display_name": "Prod AWS",
        "role_arn": "arn:aws:iam::999888777666:role/gnom-billing-readonly"
    })
    .to_string();

    let connect_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/accounts")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .header("idempotency-key", "connect-req-1")
                .header("content-type", "application/json")
                .body(Body::from(connect_payload.clone()))
                .expect("req"),
        )
        .await
        .expect("connect account");
    assert_eq!(connect_resp.status(), StatusCode::CREATED);
    let acct_body = body_json(connect_resp).await;
    let account_id = CloudAccountId(
        Uuid::parse_str(acct_body["account"]["id"].as_str().expect("account id")).expect("uuid"),
    );
    assert_eq!(acct_body["linked_accounts_discovered"], 1);
    assert!(acct_body["account"].get("external_id").is_none());

    // Exact replay with same Idempotency-Key returns identical 201 payload.
    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/accounts")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .header("idempotency-key", "connect-req-1")
                .header("content-type", "application/json")
                .body(Body::from(connect_payload))
                .expect("req"),
        )
        .await
        .expect("replay connect");
    assert_eq!(replay_resp.status(), StatusCode::CREATED);
    let replay_body = body_json(replay_resp).await;
    assert_eq!(replay_body["account"]["id"], acct_body["account"]["id"]);

    // Reusing Idempotency-Key with a DIFFERENT payload returns 409 Conflict.
    let conflict_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/accounts")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .header("idempotency-key", "connect-req-1")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "intent_id": intent_id,
                        "display_name": "Different Name",
                        "role_arn": "arn:aws:iam::999888777666:role/gnom-billing-readonly"
                    })
                    .to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("conflict connect");
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);

    // 8. Cross-tenant isolation at API layer: Tenant B cannot read Tenant A's account or impersonate Tenant A.
    let cross_header = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/accounts")
                .header("authorization", format!("Bearer {admin_b_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("cross tenant header");
    assert_eq!(cross_header.status(), StatusCode::FORBIDDEN);

    let tenant_b_get_a_acct = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/accounts/{account_id}"))
                .header("authorization", format!("Bearer {admin_b_jwt}"))
                .header("x-tenant-id", tenant_b_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("tenant b get a account");
    assert_eq!(tenant_b_get_a_acct.status(), StatusCode::NOT_FOUND);

    // 9. Seed deterministic Decimal cost facts and verify summary, timeseries, breakdown, CSV, and 422 3-way filter.
    let day = NaiveDate::from_ymd_opt(2026, 3, 10).expect("date");
    let run_id = IngestionRunId::new();
    {
        let mut tx = TenantTx::begin(&pool, tenant_a_id).await.expect("tx");
        let facts = vec![
            CostDailyFact {
                tenant_id: tenant_a_id,
                cloud_account_id: account_id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type: CostSliceType::OrgTotal,
                usage_date: day,
                sub_account_id: String::new(),
                service_category: String::new(),
                service_name: String::new(),
                region_id: String::new(),
                charge_category: String::new(),
                currency_code: CurrencyCode::usd(),
                billed_cost: Decimal::new(123456, 2),
                effective_cost: Decimal::new(110000, 2),
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id: run_id,
            },
            CostDailyFact {
                tenant_id: tenant_a_id,
                cloud_account_id: account_id,
                provider: CloudProvider::Aws,
                source_type: CostSourceType::AwsCostExplorer,
                slice_type: CostSliceType::AccountService,
                usage_date: day,
                sub_account_id: "999888777666".to_owned(),
                service_category: "Compute".to_owned(),
                service_name: "Amazon EC2".to_owned(),
                region_id: String::new(),
                charge_category: String::new(),
                currency_code: CurrencyCode::usd(),
                billed_cost: Decimal::new(123456, 2),
                effective_cost: Decimal::new(110000, 2),
                list_cost: None,
                usage_quantity: None,
                provider_metadata: json!({}),
                ingestion_run_id: run_id,
            },
        ];
        upsert_cost_daily_facts(&mut tx, &facts)
            .await
            .expect("upsert facts");
        tx.commit().await.expect("commit facts");
    }

    let summary_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/costs/summary?start_date=2026-03-01&end_date=2026-03-15&cost_basis=unblended")
                .header("authorization", format!("Bearer {viewer_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("summary");
    assert_eq!(summary_resp.status(), StatusCode::OK);
    let summary_json = body_json(summary_resp).await;
    // Exact Decimal serialized as JSON string (never IEEE-754 float).
    assert_eq!(summary_json["total_spend"], json!("1234.5600000000"));
    assert_eq!(summary_json["currency_code"], json!("USD"));

    let unsupported_3way = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/costs/breakdown?group_by=service&start_date=2026-03-01&end_date=2026-03-15&region_id=us-east-1")
                .header("authorization", format!("Bearer {viewer_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("3way");
    assert_eq!(unsupported_3way.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let csv_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/costs/export.csv?group_by=service&start_date=2026-03-01&end_date=2026-03-15")
                .header("authorization", format!("Bearer {viewer_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("csv");
    assert_eq!(csv_resp.status(), StatusCode::OK);
    assert!(
        csv_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .expect("ct")
            .starts_with("text/csv")
    );
    let csv_body = body_text(csv_resp).await;
    assert!(csv_body.contains("Amazon EC2"));
    assert!(csv_body.contains("1234.56"));

    // 10. Dead-letter replay via admin API.
    let dlq_job_id = {
        let mut tx = TenantTx::begin(&pool, tenant_a_id).await.expect("tx");
        let job = enqueue_job(
            &mut tx,
            &EnqueueJob {
                job_type: "incremental_sync_cost_explorer".to_owned(),
                dedupe_key: None,
                payload: json!({"cloud_account_id": account_id.0}),
                traceparent: None,
                max_attempts: 1,
                run_after: Utc::now(),
            },
        )
        .await
        .expect("enqueue")
        .expect("job");
        tx.commit().await.expect("commit");

        // Claim and fail into dead_letter.
        let mut claimed = None;
        for _ in 0..5 {
            if let Some(j) = claim_next_job(&pool, "test-worker", 60)
                .await
                .expect("claim")
                && j.id == job.id
            {
                claimed = Some(j);
                break;
            }
        }
        let claimed = claimed.expect("claimed job");
        let mut tx = TenantTx::begin(&pool, tenant_a_id).await.expect("tx");
        mark_failed(
            &mut tx,
            &claimed,
            "test-worker",
            "simulated fatal",
            false,
            1,
        )
        .await
        .expect("fail");
        tx.commit().await.expect("commit");
        job.id
    };

    let dlq_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/jobs/dead-letter")
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("dlq list");
    assert_eq!(dlq_list.status(), StatusCode::OK);
    let dlq_json = body_json(dlq_list).await;
    assert_eq!(dlq_json["items"].as_array().expect("items").len(), 1);

    let replay_dlq = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/jobs/{dlq_job_id}/replay"))
                .header("authorization", format!("Bearer {admin_a_jwt}"))
                .header("x-tenant-id", tenant_a_id.to_string())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("dlq replay");
    assert_eq!(replay_dlq.status(), StatusCode::OK);
    let replayed_json = body_json(replay_dlq).await;
    assert_eq!(replayed_json["status"], json!("queued"));

    // 11. Per-replica rate limiter returns RFC 7807 429 + Retry-After when burst is exhausted.
    let tight_app = build_api_router(
        state,
        &["http://localhost:3000".to_owned()],
        RateLimitConfig {
            period_ms: 60_000,
            burst_size: 2,
        },
    );
    for expected in [
        StatusCode::OK,
        StatusCode::OK,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let r = tight_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .header("x-forwarded-for", "203.0.113.42")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("rl req");
        assert_eq!(r.status(), expected);
        if expected == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(
                r.headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some("application/problem+json")
            );
            assert!(r.headers().contains_key("retry-after"));
        }
    }
}
