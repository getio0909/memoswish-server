//! 两种数据库都通过真实子进程核对凭据边界、逐版治理及只追加审计。
use memoswish_auth::{AuthConfig, AuthService};
use memoswish_core::{community::CatalogViewer, repo::Repository};
use memoswish_protocol::{CommunityReport, DeploymentMode, RegisterRequest};
use std::{
    path::Path,
    process::{Output, Stdio},
    sync::Arc,
};

use tokio::{io::AsyncWriteExt, process::Command};

async fn invoke(config: &Path, token: &str, args: &[&str]) -> Output {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_memoswishd"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("MEMOSWISH_") || key == "DATABASE_URL" {
            cli.env_remove(key);
        }
    }
    let mut child = cli
        .arg("--config")
        .arg(config)
        .arg("moderate")
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(token.as_bytes()).await.unwrap();
    child.wait_with_output().await.unwrap()
}

async fn cli_suite(dir: &Path, url: &str, repo: Arc<dyn Repository>) -> (String, String) {
    let secret = "s".repeat(32);
    let auth = AuthService::new(
        repo.clone(),
        AuthConfig {
            mode: DeploymentMode::MultiTenant,
            jwt_secret: secret.clone(),
            jwt_ttl_secs: 3600,
            registration_open: true,
        },
    )
    .unwrap();
    let register = |email: &str| RegisterRequest {
        email: email.into(),
        password: "test phrase 123456".into(),
        display_name: "Operator test".into(),
        consent: None,
        tenant_name: None,
    };
    let operator = auth.register_session(&register("operator@example.com")).await.unwrap();
    let other = auth.register_session(&register("reader@example.com")).await.unwrap();
    let workspace = |token: String| {
        let auth = auth.clone();
        async move {
            let tenant = auth.session_memberships(&token).await.unwrap()[0].tenant_id.clone();
            auth.select_session_workspace(&token, &tenant).await.unwrap().access_token
        }
    };
    let operator_ws = workspace(operator.access_token.clone()).await;
    let principal = auth.authenticate(Some(&operator_ws)).await.unwrap();
    let wildcard = auth.create_api_token(&principal, "wildcard", vec!["*".into()], None).await.unwrap();
    let jwt = memoswish_auth::token::JwtCodec::new(secret.as_bytes(), 3600)
        .unwrap()
        .issue_account(&operator.account.user_id, 0)
        .unwrap();
    let other_ws = workspace(other.access_token.clone()).await;
    let account = auth.authenticate_account(&other.access_token).await.unwrap();
    let mut config = memoswishd::Config {
        data_dir: dir.to_owned(),
        database_url: Some(url.into()),
        mode: DeploymentMode::MultiTenant,
        ..Default::default()
    };
    config.community.enabled = true;
    config.community.operator_user_ids = vec![operator.account.user_id.clone()];
    let path = dir.join("operator.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    repo.seed_community().await.unwrap();
    let deck = "starter-grid-walk";
    let report = CommunityReport {
        public_deck_id: deck.into(),
        public_version: 1,
        reason: "copyright: missing source".into(),
        card_id: None,
        note: None,
    };
    let (one, two) = tokio::join!(repo.report(&account, &report), repo.report(&account, &report));
    one.unwrap();
    two.unwrap();

    for denied in [&other_ws, &other.access_token, &wildcard.plaintext, &jwt, "lto_at_synthetic_access"] {
        let result = invoke(&path, denied, &["list-reports"]).await;
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(denied));
    }
    let run = async |args: &[&str]| {
        let result = invoke(&path, &operator.access_token, args).await;
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        result.stdout
    };
    let reports: serde_json::Value = serde_json::from_slice(&run(&["list-reports", "--limit", "1"]).await).unwrap();
    assert_eq!(reports[0]["category"], "copyright");
    assert_eq!(reports[0]["report"]["reason"], "missing source");
    assert_eq!(reports[0]["reporter_user_id"], other.account.user_id);
    let after = reports[0]["report_id"].as_str().unwrap();
    assert_eq!(run(&["list-reports", "--after-id", after]).await, b"[]\n");
    let card_report = CommunityReport {
        reason: "unclear".into(),
        card_id: Some("card-1".into()),
        note: Some("Report note".into()),
        ..report
    };
    repo.report(&account, &card_report).await.unwrap();
    let grouped: serde_json::Value = serde_json::from_slice(&run(&["list-reports", "--group-cards"]).await).unwrap();
    assert_eq!(grouped["deck_reports"].as_array().unwrap().len(), 1);
    let group = &grouped["card_groups"][0];
    assert_eq!(group["target"]["card_id"], "card-1");
    assert!(group["snapshot"]["front"].is_array());
    assert_eq!(group["reports"][0]["reporter_user_id"], other.account.user_id);
    assert_eq!(group["reports"][0]["report"]["note"], "Report note");
    let card_after = grouped["after_id"].as_str().unwrap();
    let operator_id = &operator.account.user_id;
    let self_ban =
        invoke(&path, &operator.access_token, &["ban-account", operator_id, "--reason", "self suspension"]).await;
    assert!(!self_ban.status.success());
    assert!(self_ban.stdout.is_empty());
    assert!(String::from_utf8_lossy(&self_ban.stderr).contains("operators cannot suspend their own account"));
    run(&["hide", deck, "1", "--reason", "review"]).await;
    assert!(repo.detail(CatalogViewer::Anonymous, deck, Some(1)).await.unwrap().is_none());
    run(&["restore", deck, "1", "--reason", "review complete"]).await;
    assert!(repo.detail(CatalogViewer::Anonymous, deck, Some(1)).await.unwrap().is_some());
    assert!(
        !invoke(&path, &operator.access_token, &["unpublish", deck, "2", "--reason", "stale"]).await.status.success()
    );
    run(&["unpublish", deck, "1", "--reason", "withdrawn"]).await;
    assert!(repo.detail(CatalogViewer::Anonymous, deck, None).await.unwrap().is_none());
    let user = &other.account.user_id;
    run(&["ban-publish", user, "--reason", "pending appeal"]).await;
    repo.admit_community_account(&account).await.unwrap();
    run(&["ban-account", user, "--reason", "suspended"]).await;
    run(&["ban-publish", user, "--reason", "repeat"]).await;
    assert!(repo.admit_community_account(&account).await.is_err());
    let suspended = auth.authenticate(Some(&other_ws)).await.unwrap();
    assert!(repo.access_authorize(&suspended.tenant_id, &suspended).await.is_err());
    let authority = memoswish_core::lifecycle::AccountAuthority::Account(account.clone());
    repo.export_personal(&authority).await.unwrap();
    repo.revalidate_account_export(&authority).await.unwrap();
    run(&["lift-ban", user, "--reason", "appeal accepted"]).await;
    repo.admit_community_account(&account).await.unwrap();

    // 第二个固定账户可解除已有的运营账户封禁，被封禁者自身仍不能执行处置。
    config.community.operator_user_ids.push(user.clone());
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let run_backup = async |args: &[&str]| {
        let result = invoke(&path, &other.access_token, args).await;
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    };
    run_backup(&["ban-account", operator_id, "--reason", "prior suspension"]).await;
    let lift = ["lift-ban", operator_id, "--reason", "operator recovery"];
    assert!(!invoke(&path, &operator.access_token, &lift).await.status.success());
    run_backup(&lift).await;
    assert_eq!(run(&["list-reports", "--after-id", card_after]).await, b"[]\n");
    auth.revoke_session(&operator.access_token, None).await.unwrap();
    assert!(!invoke(&path, &operator.access_token, &["list-reports"]).await.status.success());
    (operator.account.user_id, other.account.user_id)
}

type AuditRow = (String, String, String, Option<i64>, String, String, i64);

macro_rules! check_audit {
    ($pool:expr,$users:expr) => {{
        let (operator, backup) = $users;
        let rows: Vec<AuditRow> = sqlx::query_as(
            "SELECT operator_user_id,action,target_id,public_version,reason,result,created_at_ms FROM community_moderation_audit ORDER BY audit_id")
            .fetch_all($pool).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| (r.0.as_str(), r.1.as_str(), r.5.as_str())).collect::<Vec<_>>(),
            [
                (operator.as_str(), "list-reports", "ok"),
                (&operator, "list-reports", "ok"),
                (&operator, "list-reports", "ok"),
                (&operator, "ban-account", "forbidden"),
                (&operator, "hide", "ok"),
                (&operator, "restore", "ok"),
                (&operator, "unpublish", "conflict"),
                (&operator, "unpublish", "ok"),
                (&operator, "ban-publish", "ok"),
                (&operator, "ban-account", "ok"),
                (&operator, "ban-publish", "ok"),
                (&operator, "lift-ban", "ok"),
                (&backup, "ban-account", "ok"),
                (&backup, "lift-ban", "ok"),
                (&operator, "list-reports", "ok"),
            ]
        );
        assert!(rows.iter().all(|r| r.6 > 0));
        assert_eq!((rows[3].2.as_str(), rows[3].3, rows[3].4.as_str()), (operator.as_str(), None, "self suspension"));
        assert_eq!((rows[6].2.as_str(), rows[6].3, rows[6].4.as_str()), ("starter-grid-walk", Some(2), "stale"));
        assert_eq!((rows[13].2.as_str(), rows[13].4.as_str()), (operator.as_str(), "operator recovery"));
        assert!(sqlx::query("UPDATE community_moderation_audit SET reason='changed'").execute($pool).await.is_err());
        assert!(sqlx::query("DELETE FROM community_moderation_audit").execute($pool).await.is_err());
    }};
}

fn directory() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_community_moderation_cli() {
    let dir = directory();
    let url = format!("sqlite://{}", dir.join("community.db").display());
    let repo = Arc::new(memoswish_storage::sqlite::SqliteRepository::connect(&url).await.unwrap());
    let user = cli_suite(&dir, &url, repo.clone()).await;
    check_audit!(repo.pool(), user);
    assert!(
        sqlx::query(
            "INSERT OR REPLACE INTO community_moderation_audit SELECT * FROM community_moderation_audit LIMIT 1"
        )
        .execute(repo.pool())
        .await
        .is_err()
    );
    repo.pool().close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_moderation_cli() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&std::env::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        let dir = directory();
        let repo = Arc::new(fixture.repository(3).await.unwrap());
        let user = cli_suite(&dir, &fixture.database_url(), repo.clone()).await;
        check_audit!(repo.pool(), user);
        repo.pool().close().await;
        std::fs::remove_dir_all(dir).unwrap();
        fixture.cleanup().await;
    });
}
