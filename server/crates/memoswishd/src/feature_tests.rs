//! 独立认证能力与资源上限的组装回归。
use crate::{app::AppState, config::Config};
use memoswish_auth::Metric;
use memoswish_protocol::{DeploymentMode, RegisterRequest};

#[tokio::test]
async fn feature_matrix_quota_selection_and_metering_are_independent_of_authentication() {
    for mode in [DeploymentMode::SingleUser, DeploymentMode::MultiTenant] {
        let dir = std::env::temp_dir().join(format!("memoswish-e2-{}", memoswish_core::ids::new_id()));
        let cfg =
            Config { mode, data_dir: dir.clone(), seed_demo: false, registration_open: true, ..Config::default() };
        let st = AppState::build(cfg).await.unwrap();
        let p = if mode == DeploymentMode::SingleUser {
            st.services.auth.authenticate(None).await.unwrap()
        } else {
            let auth = st
                .services
                .auth
                .register(&RegisterRequest {
                    email: "quota@example.com".into(),
                    password: "strong-password-123".into(),
                    display_name: "Quota".into(),
                    consent: None,
                    tenant_name: None,
                })
                .await
                .unwrap();
            st.services.auth.authenticate(Some(&auth.access_token)).await.unwrap()
        };
        assert_eq!(st.services.quota.name(), "unlimited");
        for metric in Metric::ALL {
            st.services.quota.consume(&p, metric, 5_000_001).await.unwrap();
        }
        let usage = st.services.quota.snapshot(&p).await.unwrap();
        assert_eq!(usage.plan, "self_hosted");
        assert!(usage.metrics.iter().all(|metric| metric.limit.is_none() && metric.used == 5_000_001));
        assert!(!st.config.oauth.enabled && !st.config.oidc.enabled);
        assert!(!st.server_info().features.iter().any(|f| f == "mcp-oauth-workspace"));
        assert!(st.server_info().oidc_providers.is_empty());
        crate::runtime::cleanup_test_app(dir, &[&st]).await;
    }
}

async fn configured_resource_policy_case(database_url: Option<String>) {
    use memoswish_auth::quota::{ResourceLimits, current_period};
    use memoswish_core::CoreError;

    let dir = std::env::temp_dir().join(format!("memoswish-policy-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config {
        mode: DeploymentMode::MultiTenant,
        data_dir: dir.clone(),
        database_url,
        seed_demo: false,
        registration_open: true,
        resource_policy: ResourceLimits {
            monthly_tts_chars: Some(5),
            monthly_mcp_calls: Some(2),
            monthly_card_writes: Some(0),
            ..Default::default()
        },
        ..Default::default()
    })
    .await
    .unwrap();
    let register = async |email: &str| {
        let response = st
            .services
            .auth
            .register(&RegisterRequest {
                email: email.into(),
                password: "strong-password-123".into(),
                display_name: "Quota".into(),
                consent: None,
                tenant_name: None,
            })
            .await
            .unwrap();
        st.services.auth.authenticate(Some(&response.access_token)).await.unwrap()
    };
    let p = register("quota-one@example.com").await;
    let other = register("quota-two@example.com").await;
    let policy = &st.services.quota;
    assert_eq!(policy.name(), "configured");

    // 已有数据库用量与并发请求共同占用配置上限。
    st.repo.add_usage(&p.tenant_id, "mcp_calls", &current_period(), 1).await.unwrap();
    let (one, two) = tokio::join!(policy.consume(&p, Metric::McpCalls, 1), policy.consume(&p, Metric::McpCalls, 1));
    assert_eq!(one.is_ok(), two.is_err());
    assert!(matches!(one.and(two), Err(CoreError::QuotaExceeded(_))));
    policy.consume(&other, Metric::McpCalls, 2).await.unwrap();
    assert!(matches!(policy.consume(&p, Metric::CardWrites, 1).await, Err(CoreError::QuotaExceeded(_))));
    assert_eq!(policy.card_write_limit(&p.tenant_id).await.unwrap(), Some(0));
    assert_eq!(policy.tts_limit(&other.tenant_id).await.unwrap(), Some(5));
    assert!(policy.consume(&p, Metric::McpCalls, u64::MAX).await.is_err());
    let snap = policy.snapshot(&p).await.unwrap();
    let actual: Vec<_> =
        snap.metrics.iter().map(|metric| (metric.metric.as_str(), metric.used, metric.limit)).collect();
    assert_eq!(actual, vec![("tts_chars", 0, Some(5)), ("mcp_calls", 2, Some(2)), ("card_writes", 0, Some(0))]);
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn sqlite_configured_resource_policy() {
    configured_resource_policy_case(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_configured_resource_policy() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let (fixture, url) = postgres_database(&owner).await;
        configured_resource_policy_case(Some(url)).await;
        fixture.cleanup().await;
    });
}

fn legacy_default_config(data_dir: std::path::PathBuf, database_url: String) -> Config {
    let mut config =
        Config::parse_with_env("mode = 'multi_tenant'\ndefault_plan = 'free'\nseed_demo = false", &|_| None).unwrap();
    config.data_dir = data_dir;
    config.database_url = Some(database_url);
    config
}

macro_rules! default_plan_upgrade_keeps_unlimited_metering {
    ($pool:expr, $migrator:expr, $config:expr) => {{
        let pool = $pool;
        let full = $migrator;
        let old = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                full.iter().take_while(|migration| migration.version < 43).cloned().collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO tenants(id,name,plan,created_at) VALUES('legacy','Legacy','free','2000-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let period = memoswish_auth::quota::current_period();
        sqlx::query("INSERT INTO usage_counters(tenant_id,metric,period,amount) VALUES('legacy','mcp_calls',$1,7)")
            .bind(&period)
            .execute(&pool)
            .await
            .unwrap();
        let config = $config;
        let state = AppState::build(config.clone()).await.unwrap();
        assert_eq!(state.config.default_plan, "free");
        assert_eq!(state.config.resource_policy, Default::default());
        assert_eq!(state.repo.get_tenant("legacy").await.unwrap().unwrap().plan, "self_hosted");
        let version: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations").fetch_one(&pool).await.unwrap();
        assert_eq!(version, full.iter().last().unwrap().version);
        assert_eq!(state.repo.get_usage("legacy", "mcp_calls", &period).await.unwrap(), 7);

        let principal = memoswish_core::Principal {
            tenant_id: "legacy".into(),
            ..memoswish_core::Principal::local_owner("session")
        };
        let quota = &state.services.quota;
        assert_eq!(quota.name(), "unlimited");
        assert_eq!(quota.card_write_limit("legacy").await.unwrap(), None);
        assert_eq!(quota.tts_limit("legacy").await.unwrap(), None);
        for metric in Metric::ALL {
            quota.consume(&principal, metric, 5_000_001).await.unwrap();
        }
        let usage = quota.snapshot(&principal).await.unwrap();
        assert_eq!(usage.plan, "self_hosted");
        let actual: Vec<_> =
            usage.metrics.iter().map(|metric| (metric.metric.as_str(), metric.used, metric.limit)).collect();
        assert_eq!(
            actual,
            vec![("tts_chars", 5_000_001, None), ("mcp_calls", 5_000_008, None), ("card_writes", 5_000_001, None)]
        );
        pool.close().await;
        crate::runtime::cleanup_test_app(config.data_dir, &[&state]).await;
    }};
}

#[tokio::test]
async fn sqlite_default_plan_upgrade_keeps_unlimited_metering() {
    let dir = std::env::temp_dir().join(format!("memoswish-legacy-policy-{}", memoswish_core::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("legacy.db");
    let cfg = legacy_default_config(dir, format!("sqlite://{}", path.display()));
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal);
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect_with(options).await.unwrap();
    default_plan_upgrade_keeps_unlimited_metering!(pool, sqlx::migrate!("../memoswish-storage/migrations/sqlite"), cfg);
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL and psql"]
fn postgres_default_plan_upgrade_keeps_unlimited_metering() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        let url = fixture.database_url();
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        let dir = std::env::temp_dir().join(format!("memoswish-legacy-policy-{}", memoswish_core::ids::new_id()));
        let cfg = legacy_default_config(dir, url);
        default_plan_upgrade_keeps_unlimited_metering!(
            pool,
            sqlx::migrate!("../memoswish-storage/migrations/postgres"),
            cfg
        );
        fixture.cleanup().await;
    });
}

#[tokio::test]
async fn feature_matrix_runtime_requirements_fail_before_creating_data() {
    for (capability, compiled) in [("mcp-oauth", cfg!(feature = "mcp-oauth")), ("oidc", cfg!(feature = "oidc"))] {
        let dir = std::env::temp_dir().join(format!("memoswish-e2-invalid-{}", memoswish_core::ids::new_id()));
        let mut cfg = Config { data_dir: dir.clone(), mode: DeploymentMode::MultiTenant, ..Config::default() };
        if capability == "mcp-oauth" {
            cfg.oauth.enabled = true;
        } else {
            cfg.oidc.enabled = true;
        }
        if compiled {
            cfg.mode = DeploymentMode::SingleUser;
        }
        let error = AppState::build(cfg.clone()).await.err().unwrap().to_string();
        assert!(error.contains(if compiled { "multi_tenant" } else { capability }), "{error}");
        assert!(!dir.exists());
        if compiled {
            cfg.mode = DeploymentMode::MultiTenant;
            if capability == "mcp-oauth" {
                cfg.mcp.http_enabled = false;
            }
            assert!(AppState::build(cfg.clone()).await.is_err());
            assert!(!dir.exists());
            cfg.mcp.http_enabled = true;
            // 已编译仍拒绝无效 URL、密钥与提供者配置。
            assert!(AppState::build(cfg).await.is_err());
            assert!(!dir.exists());
        }
    }
}

#[test]
fn feature_matrix_reports_only_compiled_capabilities() {
    let features = crate::app::compiled_features();
    for (name, enabled) in [
        ("mcp-oauth", cfg!(feature = "mcp-oauth")),
        ("oidc", cfg!(feature = "oidc")),
        ("postgres", cfg!(feature = "postgres")),
        ("s3", cfg!(feature = "s3")),
        ("redis", cfg!(feature = "redis")),
    ] {
        assert_eq!(features.iter().any(|f| f == name), enabled);
    }
}

// 借助既有夹具创建 schema，再将其受保护连接参数传给真实 daemon 组装。
#[cfg(feature = "postgres")]
pub(crate) async fn postgres_database(
    owner: &memoswish_storage::pg_test_support::PgTest,
) -> (memoswish_storage::pg_test_support::PgFixture, String) {
    let raw =
        crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").expect("MEMOSWISH_TEST_POSTGRES_URL is required");
    let fixture = owner.fixture(&raw).await;
    let repo = fixture.repository(2).await.unwrap();
    let schema: String = sqlx::query_scalar("SELECT current_schema()").fetch_one(repo.pool()).await.unwrap();
    let mut url = url::Url::parse(&raw).unwrap();
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"))
        .append_pair("application_name", &schema);
    repo.pool().close().await;
    (fixture, url.into())
}

#[tokio::test]
async fn feature_matrix_disabled_oidc_preserves_pending_account_only_revocation() {
    let dir = std::env::temp_dir().join(format!("memoswish-e2-pending-{}", memoswish_core::ids::new_id()));
    let cfg = Config { data_dir: dir.clone(), seed_demo: false, ..Config::default() };
    let st = AppState::build(cfg.clone()).await.unwrap();
    let key = "tenants/local/keep.wav";
    st.store.put(key, b"keep".to_vec(), "audio/wav").await.unwrap();
    let job = memoswish_core::identity::ErasureJob {
        id: memoswish_core::ids::new_id(),
        tenant_id: None,
        purge_assets: false,
        credentials: vec![("legacy-provider".into(), "synthetic-encrypted-credential".into())],
    };
    // 模拟旧商业构建留下的持久任务；不修改 schema 或真实密钥。
    let db = memoswish_storage::sqlite::SqliteRepository::connect(&cfg.database_url()).await.unwrap();
    sqlx::query("INSERT INTO account_erasure_jobs (id, body) VALUES (?, ?)")
        .bind(&job.id)
        .bind(serde_json::to_string(&job).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    db.pool().close().await;
    crate::runtime::drain_test_state(&st).await;
    drop(st);
    let restarted = AppState::build(cfg).await.unwrap();
    assert!(crate::account::finish(&restarted, &job).await.is_err());
    crate::account::cleanup(&restarted).await.unwrap();
    let pending = restarted.repo.account_erasure_jobs().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(serde_json::to_value(&pending[0]).unwrap(), serde_json::to_value(&job).unwrap());
    assert_eq!(restarted.store.get(key).await.unwrap().unwrap().bytes, b"keep");
    crate::runtime::cleanup_test_app(dir, &[&restarted]).await;
}
