#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use gnom_db::{PoolConfig, connect_pool, run_migrations};
use postgresql_embedded::{PostgreSQL, Settings, VersionReq};
use sqlx::{PgPool, Row};
use tokio::sync::OnceCell;
use url::Url;
use uuid::Uuid;

pub struct EmbeddedServerGuard {
    pub admin_url: String,
    pub pg_bin_dir: Option<PathBuf>,
    _embedded: Option<PostgreSQL>,
}

static SHARED_PG: OnceCell<Arc<EmbeddedServerGuard>> = OnceCell::const_new();

async fn shared_server() -> Arc<EmbeddedServerGuard> {
    SHARED_PG
        .get_or_init(|| async {
            if let Ok(admin_url) = std::env::var("GNOM_TEST_ADMIN_DATABASE_URL") {
                return Arc::new(EmbeddedServerGuard {
                    admin_url,
                    pg_bin_dir: None,
                    _embedded: None,
                });
            }

            let cache_dir =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-embedded-cache");
            let data_dir = std::env::temp_dir().join(format!("gnom-pg-data-{}", Uuid::new_v4()));

            let mut settings = Settings {
                version: VersionReq::parse("=17.4.0").expect("valid pg version req"),
                installation_dir: cache_dir,
                data_dir,
                temporary: true,
                ..Settings::default()
            };
            settings.password = "postgres".to_owned();

            let mut pg = PostgreSQL::new(settings);
            if let Err(err) = pg.setup().await {
                let msg = err.to_string();
                let compat_link = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/pg-embedded-cache/17.4.0/lib/libxml2.so.2");
                let system_libxml = PathBuf::from("/usr/lib/x86_64-linux-gnu/libxml2.so.16");
                if msg.contains("libxml2.so.2") && !compat_link.exists() && system_libxml.exists() {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&system_libxml, &compat_link);
                    pg.setup()
                        .await
                        .expect("setup embedded PostgreSQL 17 after libxml2 compat");
                } else {
                    panic!("setup embedded PostgreSQL 17: {err:?}");
                }
            }
            pg.start().await.expect("start embedded PostgreSQL 17");

            let admin_url = pg.settings().url("postgres");
            let pg_bin_dir = Some(pg.settings().binary_dir());

            Arc::new(EmbeddedServerGuard {
                admin_url,
                pg_bin_dir,
                _embedded: Some(pg),
            })
        })
        .await
        .clone()
}

pub struct TestDb {
    pub db_name: String,
    pub admin_url: String,
    pub app_url: String,
    pub admin_pool: PgPool,
    pub app_pool: PgPool,
    pub pg_bin_dir: Option<PathBuf>,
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

pub async fn setup_test_db() -> TestDb {
    let server = shared_server().await;
    let db_name = format!("gnom_test_{}", Uuid::new_v4().simple());

    let root_pool = connect_pool(&server.admin_url, &PoolConfig::default())
        .await
        .expect("connect root postgres");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&root_pool)
        .await
        .expect("create isolated test database");
    root_pool.close().await;

    let admin_url = replace_db_and_creds(&server.admin_url, &db_name, None);
    let admin_pool = connect_pool(&admin_url, &PoolConfig::default())
        .await
        .expect("connect test db as admin");
    run_migrations(&admin_pool)
        .await
        .expect("run migrations on test db");

    // Verify gnom_app is strictly non-superuser and NOBYPASSRLS.
    let role_row =
        sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = 'gnom_app'")
            .fetch_one(&admin_pool)
            .await
            .expect("gnom_app role exists");
    let is_super: bool = role_row.try_get("rolsuper").expect("rolsuper");
    let bypass_rls: bool = role_row.try_get("rolbypassrls").expect("rolbypassrls");
    assert!(!is_super, "gnom_app MUST NOT be superuser");
    assert!(!bypass_rls, "gnom_app MUST NOT have BYPASSRLS");

    let app_url = replace_db_and_creds(
        &server.admin_url,
        &db_name,
        Some(("gnom_app", "gnom_app_dev_password")),
    );
    let app_pool = connect_pool(&app_url, &PoolConfig::default())
        .await
        .expect("connect test db as non-superuser gnom_app");

    TestDb {
        db_name,
        admin_url,
        app_url,
        admin_pool,
        app_pool,
        pg_bin_dir: server.pg_bin_dir.clone(),
    }
}
