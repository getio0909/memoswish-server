//! 真实路由验证旧账户默认拒绝、第一方分离更新及委托继承。
use crate::{app::AppState, config::Config};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
async fn send(st: &AppState, method: &str, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = crate::auth_defenses::test_router(st.clone())
        .oneshot(req.body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) }).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap() })
}
#[tokio::test]
async fn privacy_routes_and_delegated_enforcement() {
    let dir = std::env::temp_dir().join(format!("memoswish-privacy-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        registration_open: true,
        privacy: memoswish_protocol::examples::sample_privacy_policy(),
        ..Default::default()
    })
    .await
    .unwrap();
    // 已有账户由测试运营方预置；公开托管开户仍被关闭。
    let provisioner = memoswish_auth::AuthService::new(
        st.repo.clone(),
        memoswish_auth::AuthConfig {
            mode: memoswish_protocol::DeploymentMode::MultiTenant,
            jwt_secret: "privacy-fixture-signing-key-32-bytes".into(),
            jwt_ttl_secs: 3600,
            registration_open: true,
            default_plan: "free".into(),
        },
    )
    .unwrap();
    provisioner
        .register(&memoswish_protocol::RegisterRequest {
            email: "privacy@example.invalid".into(),
            password: "privacy-password123".into(),
            display_name: "Privacy".into(),
            tenant_name: None,
        })
        .await
        .unwrap();
    let jwt = st
        .services
        .auth
        .login(&memoswish_protocol::LoginRequest {
            email: "privacy@example.invalid".into(),
            password: "privacy-password123".into(),
        })
        .await
        .unwrap()
        .access_token;
    assert_eq!(send(&st, "GET", "/v1/privacy/policy", None, Value::Null).await.0, StatusCode::OK);
    assert_eq!(send(&st, "GET", "/v1/privacy/state", None, Value::Null).await.0, StatusCode::UNAUTHORIZED);
    let (status, initial) = send(&st, "GET", "/v1/privacy/state", Some(&jwt), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["revision"], 0);
    assert_eq!(send(&st, "GET", "/v1/feed", Some(&jwt), Value::Null).await.0, StatusCode::FORBIDDEN);
    let mut state = initial;
    for (kind, version, value) in [
        ("notice", "notice-v1", ""),
        ("terms", "terms-v1", ""),
        ("age", "notice-v1", "example-region"),
        ("external_ai", "provider-policy-v1", ""),
    ] {
        let (status, next) = send(
            &st,
            "POST",
            "/v1/privacy/state",
            Some(&jwt),
            json!({"expected_revision":state["revision"],"kind":kind,"version":version,"decision":true,"value":value}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{next}");
        state = next;
    }
    assert_eq!(send(&st, "GET", "/v1/feed", Some(&jwt), Value::Null).await.0, StatusCode::OK);
    assert_eq!(send(&st,"POST","/v1/privacy/state",Some(&jwt),json!({"expected_revision":state["revision"],"kind":"notice","version":"notice-v1","decision":true,"user_id":"someone-else"})).await.0,StatusCode::BAD_REQUEST);
    assert!(!st.services.auth.registration_open());
    let p = st.services.auth.authenticate(Some(&jwt)).await.unwrap();
    let token = st.services.auth.create_api_token(&p, "privacy test", vec!["*".into()], None).await.unwrap();
    assert_eq!(send(&st,"POST","/v1/privacy/state",Some(&token.plaintext),json!({"expected_revision":state["revision"],"kind":"external_ai","version":"provider-policy-v1","decision":true})).await.0,StatusCode::FORBIDDEN);
    let (status,withdrawn)=send(&st,"POST","/v1/privacy/state",Some(&jwt),json!({"expected_revision":state["revision"],"kind":"external_ai","version":"provider-policy-v1","decision":false})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(withdrawn["purpose_records"].as_array().unwrap().iter().all(|r| r["decision"] == false));
    let delegated = st.services.auth.authenticate(Some(&token.plaintext)).await.unwrap();
    assert!(st.services.auth.admit_privacy_purpose(&delegated, "external_ai", None).await.is_err());
    let mcp = memoswish_mcp::tools::call(&st.services, &delegated, "deck_list", json!({})).await;
    assert!(mcp.is_ok());
    let denied=send(&st,"POST","/v1/privacy/state",Some(&jwt),json!({"expected_revision":withdrawn["revision"],"kind":"age","version":"notice-v1","decision":false,"value":"underage"})).await;
    assert_eq!(denied.0, StatusCode::OK);
    assert_eq!(send(&st, "GET", "/v1/decks", Some(&token.plaintext), Value::Null).await.0, StatusCode::FORBIDDEN);
    let mcp = memoswish_mcp::tools::call(&st.services, &delegated, "deck_list", json!({})).await;
    assert!(matches!(mcp, Err(memoswish_mcp::tools::CallError::Domain(memoswish_core::CoreError::Forbidden(_)))));
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn hosted_signup_cannot_persist_identity_before_eligibility() {
    let dir = std::env::temp_dir().join(format!("memoswish-privacy-signup-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        privacy: memoswish_protocol::examples::sample_privacy_policy(),
        ..Default::default()
    })
    .await
    .unwrap();
    let invalid = AppState::build(Config {
        data_dir: dir.join("invalid-hosted"),
        privacy: memoswish_protocol::examples::sample_privacy_policy(),
        ..Default::default()
    })
    .await
    .err()
    .unwrap();
    assert!(invalid.to_string().contains("hosted privacy enforcement requires authenticated multi-tenant mode"));
    let body = json!({"email":"unknown-age@example.invalid","password":"password123","display_name":"Unknown"});
    for uri in ["/v1/auth/register", "/v1/auth/sessions/register"] {
        assert_eq!(send(&st, "POST", uri, None, body.clone()).await.0, StatusCode::FORBIDDEN);
    }
    // OIDC 账户自动创建也调用同一个 registration_open 判定。
    assert!(!st.services.auth.registration_open());
    assert!(st.repo.account_by_email("unknown-age@example.invalid").await.unwrap().is_none());
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

pub(crate) async fn get_raw(st: &AppState, path: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    get_raw_from(crate::auth_defenses::test_router(st.clone()), path).await
}

async fn get_raw_from(router: axum::Router, path: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let response =
        router.oneshot(Request::builder().method("GET").uri(path).body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

pub(crate) fn sample_community_legal_config(base_url: &str) -> crate::LegalPagesConfig {
    crate::LegalPagesConfig {
        enabled: true,
        public_base_url: base_url.into(),
        acceptable_use_version: "community-aup-2026-12".into(),
        effective_date: "2026-12-06".into(),
        operator_name: "Example & Co <Maintainer>".into(),
        operator_contact: "maintainer@example.com".into(),
        report_contact: "https://community.example.com/memoswish/report".into(),
        service_region: "Germany (EU)".into(),
        shutdown_notice_days: 14,
        retention: crate::LegalRetentionConfig {
            backup_max_age_days: 14,
            access_log_days: 14,
            expired_auth_metadata_days: 7,
            erasure_target_days: 30,
        },
    }
}

fn sample_community_privacy() -> memoswish_protocol::PrivacyPolicy {
    memoswish_protocol::PrivacyPolicy {
        hosted: true,
        notice_version: "community-notice-2026-12".into(),
        terms_version: "community-terms-2026-12".into(),
        privacy_url: String::new(),
        terms_url: String::new(),
        allowed_regions: vec!["eu-adult".into(), "us-adult".into()],
        purpose_versions: Default::default(),
    }
}

pub(crate) async fn legal_metadata(st: &AppState) -> Value {
    let (status, _, body) = get_raw(st, "/legal/policy.json").await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

fn disclosure_config() -> Config {
    Config {
        data_dir: std::env::temp_dir().join(format!("memoswish-legal-facts-{}", memoswish_core::ids::new_id())),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        seed_demo: false,
        privacy: memoswish_protocol::PrivacyPolicy { hosted: false, ..sample_community_privacy() },
        legal: sample_community_legal_config("https://community.example.com"),
        ..Default::default()
    }
}

#[tokio::test]
async fn external_ai_disclosure_follows_paid_request_admission() {
    use memoswish_protocol::{ExplainDisposition, ExplainRequest, PrivacyUpdate, RegisterRequest, examples};

    let provider = tokio::net::TcpListener::bind(("localhost", 0)).await.unwrap();
    let endpoint = format!("http://localhost:{}", provider.local_addr().unwrap().port());
    let ai = memoswish_content::AiExplainConfig {
        base_url: Some(endpoint),
        api_key: Some("synthetic-test-key".into()),
        ..Default::default()
    };
    let mut cfg = disclosure_config();
    cfg.registration_open = true;
    cfg.ai = ai.clone();
    cfg.privacy.purpose_versions.insert("external_ai".into(), "ai-v1".into());
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    let session = st
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "learner@example.com".into(),
            password: "synthetic-test-password".into(),
            display_name: "Learner".into(),
            tenant_name: None,
        })
        .await
        .unwrap();
    let auth = &st.services.auth;
    let memberships = auth.session_memberships(&session.access_token).await.unwrap();
    let workspace = auth.select_session_workspace(&session.access_token, &memberships[0].tenant_id).await.unwrap();
    let p = auth.authenticate(Some(&workspace.access_token)).await.unwrap();
    let deck = examples::sample_deck();
    st.repo.insert_deck(&p.tenant_id, &deck).await.unwrap();
    let mut card = examples::sample_card();
    card.deck_id = deck.id;
    card.tts = None;
    card.bgm = None;
    st.repo.insert_card(&p.tenant_id, &card).await.unwrap();
    let policy = st.services.auth.privacy_policy();
    for (kind, version, value) in [
        ("notice", policy.notice_version.as_str(), ""),
        ("terms", policy.terms_version.as_str(), ""),
        ("age", policy.notice_version.as_str(), "eu-adult"),
        ("external_ai", "ai-v1", ""),
    ] {
        let current = st.services.auth.privacy_state(&p).await.unwrap();
        st.services
            .auth
            .update_privacy(
                &p,
                &PrivacyUpdate {
                    expected_revision: current.revision,
                    kind: kind.into(),
                    version: version.into(),
                    decision: true,
                    value: value.into(),
                },
            )
            .await
            .unwrap();
    }
    let local = st
        .services
        .explain_card(&p, &card.id, &ExplainRequest { request_id: Some("no-budget".into()), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(local.provider, memoswish_content::explain::BUILTIN_PROVIDER);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(20), provider.accept()).await.is_err());

    let budget = crate::tests::explanation_test_policy();
    for (case, configured, enabled) in [
        ("unconfigured", false, false),
        ("missing-key", false, false),
        ("missing-budget", true, false),
        ("unsupported", true, false),
        ("expired", true, false),
        ("api-role", true, false),
        ("missing-purpose", true, false),
        ("enabled", true, true),
    ] {
        let mut state = st.clone();
        let mut ai = ai.clone();
        ai.budget = Some(budget.clone());
        match case {
            "unconfigured" => ai = Default::default(),
            "missing-key" => ai.api_key = None,
            "missing-budget" => ai.budget = None,
            "unsupported" => ai.base_url = Some("https://unsupported.example.com/v1".into()),
            "expired" => ai.budget.as_mut().unwrap().valid_until_ms = 1,
            "api-role" => state.services.media = state.services.media.with_execution(false),
            "missing-purpose" => {
                let mut policy = policy.clone();
                policy.purpose_versions.remove("external_ai");
                state.services.auth = state.services.auth.with_privacy_policy(policy).unwrap();
            }
            _ => {}
        }
        state.services.content = state.services.content.with_ai_config(ai);
        let facts = &legal_metadata(&state).await["service_facts"];
        assert_eq!(facts["external_ai_provider_configured"], configured, "{case}");
        assert_eq!(facts["external_ai_enabled"], enabled, "{case}");
        for path in ["/legal/terms", "/legal/privacy"] {
            let (_, _, page) = get_raw(&state, path).await;
            assert_eq!(page.contains("Transfers are enabled for eligible requests"), enabled, "{case} {path}");
            assert_eq!(page.contains("符合条件的请求可外发"), enabled, "{case} {path}");
            assert_eq!(page.contains("A provider is configured."), configured, "{case} {path}");
            assert_eq!(page.contains("已配置外部服务"), configured, "{case} {path}");
            if path == "/legal/privacy" {
                assert_eq!(page.contains("can send selected card text"), enabled);
                assert_eq!(page.contains("发送选定的卡片文本"), enabled);
            }
        }
        if enabled {
            use std::sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let upstream = axum::Router::new()
                .route(
                    "/v1/chat/completions",
                    axum::routing::post(
                        |axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>| async move {
                            calls.fetch_add(1, Ordering::Relaxed);
                            StatusCode::BAD_GATEWAY
                        },
                    ),
                )
                .with_state(calls.clone());
            let server = tokio::spawn(async move {
                axum::serve(provider, upstream).await.unwrap();
            });
            let result = state
                .services
                .explain_card(
                    &p,
                    &card.id,
                    &ExplainRequest { request_id: Some("valid-budget".into()), ..Default::default() },
                )
                .await
                .unwrap();
            let operation = result.operation.unwrap();
            assert_eq!(operation.disposition, ExplainDisposition::Unresolved);
            assert_eq!(operation.accounting.unwrap().attempts, 1);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            server.abort();
            break;
        }
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn speech_disclosure_requires_registered_external_engine_and_purpose() {
    use memoswish_core::tts::TtsEngine;
    use memoswish_media::tts::{
        command::{CommandTts, CommandTtsConfig},
        http::{HttpTts, HttpTtsConfig},
    };
    use std::sync::Arc;

    let cfg = disclosure_config();
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    for (engine, purpose, configured, enabled) in [
        ("local-command", true, false, false),
        ("external-command", false, true, false),
        ("external-command", true, true, true),
        ("http", true, true, true),
    ] {
        let mut state = st.clone();
        let mut policy = st.services.auth.privacy_policy().clone();
        if purpose {
            policy.purpose_versions.insert("external_tts".into(), "speech-v1".into());
        }
        let provider: Arc<dyn TtsEngine> = if engine == "http" {
            Arc::new(HttpTts::new(HttpTtsConfig {
                endpoint: "https://speech.example.com/v1".into(),
                ..Default::default()
            }))
        } else {
            Arc::new(CommandTts::new(CommandTtsConfig {
                id: "speech-fixture".into(),
                program: "false".into(),
                args: vec![],
                default_voice: "default".into(),
                text_via_stdin: true,
                timeout_secs: 1,
                external_transfer: engine == "external-command",
            }))
        };
        // API 可受理发往独立 worker 的持久语音任务。
        state.services.media = memoswish_media::MediaService::new(
            st.repo.clone(),
            st.store.clone(),
            st.services.quota.clone(),
            vec![provider.clone()],
            provider.id(),
        )
        .unwrap()
        .with_privacy_policy(policy)
        .with_execution(false);
        let facts = &legal_metadata(&state).await["service_facts"];
        assert_eq!(facts["external_tts_provider_configured"], configured, "{engine}");
        assert_eq!(facts["external_tts_enabled"], enabled, "{engine}");
        let (_, _, notice) = get_raw(&state, "/legal/privacy").await;
        assert_eq!(notice.contains("can send text to the configured speech engine"), enabled);
        assert_eq!(notice.contains("向配置的语音引擎发送文本"), enabled);
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn diagnostic_disclosure_uses_recipient_version_and_execution_role() {
    use crate::deployment::Role;
    let mut cfg = disclosure_config();
    cfg.diagnostic_forwarding = crate::DiagnosticForwardingConfig {
        enabled: true,
        endpoint: "https://diagnostics.example.com/api/1/envelope/".into(),
        public_key: "synthetic123".into(),
        ..Default::default()
    };
    let version = cfg.diagnostic_forwarding.recipient_version();
    cfg.diagnostic_forwarding.purpose_version = version.clone();
    cfg.privacy.purpose_versions.insert("diagnostics".into(), version);
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    for (role, current_recipient, enabled) in
        [(Role::AllInOne, true, true), (Role::Api, true, false), (Role::AllInOne, false, false)]
    {
        let mut state = st.clone();
        let config = std::sync::Arc::make_mut(&mut state.config);
        config.role = role;
        if !current_recipient {
            config.diagnostic_forwarding.endpoint = "https://other.example.com/api/1/envelope/".into();
        }
        assert_eq!(legal_metadata(&state).await["service_facts"]["diagnostic_forwarding_enabled"], enabled);
        let (_, _, page) = get_raw(&state, "/legal/privacy").await;
        assert_eq!(page.contains("Forwarding sends structured diagnostic records."), enabled);
        assert_eq!(page.contains("转发内容为结构化诊断记录"), enabled);
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn registration_disclosure_follows_the_register_route() {
    use memoswish_auth::{AuthConfig, AuthService};

    let cfg = disclosure_config();
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    for (hosted, configured, enabled) in [(false, false, false), (true, true, false), (false, true, true)] {
        let mut state = st.clone();
        let mut policy = st.config.effective_privacy_policy();
        policy.hosted = hosted;
        state.services.auth = AuthService::new(
            st.repo.clone(),
            AuthConfig {
                mode: st.config.mode,
                jwt_secret: "synthetic-registration-signing-key".into(),
                jwt_ttl_secs: st.config.jwt_ttl_secs,
                registration_open: configured,
                default_plan: st.config.default_plan.clone(),
            },
        )
        .unwrap()
        .with_privacy_policy(policy)
        .unwrap();
        assert_eq!(legal_metadata(&state).await["registration_open"], enabled);
        let (_, _, page) = get_raw(&state, "/legal/terms").await;
        assert_eq!(page.contains("Self-service registration is open."), enabled);
        assert_eq!(page.contains("自助注册已开放"), enabled);
        let (status, _) = send(
            &state,
            "POST",
            "/v1/auth/register",
            None,
            json!({
                "email":"signup@example.com", "password":"synthetic-test-password", "display_name":"Test Learner"
            }),
        )
        .await;
        assert_eq!(status, if enabled { StatusCode::OK } else { StatusCode::FORBIDDEN });
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn mcp_disclosure_tracks_http_routes() {
    let cfg = disclosure_config();
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    for enabled in [false, true] {
        let mut state = st.clone();
        std::sync::Arc::make_mut(&mut state.config).mcp.http_enabled = enabled;
        let (status, _, _) = get_raw(&state, "/mcp").await;
        assert_eq!(status != StatusCode::NOT_FOUND, enabled);
        let facts = &legal_metadata(&state).await["service_facts"];
        assert_eq!(facts["mcp_http_enabled"], enabled);
        assert_eq!(facts["mcp_oauth_enabled"], false);
        let (_, _, page) = get_raw(&state, "/legal/terms").await;
        assert_eq!(page.contains("HTTP MCP is available."), enabled);
        assert_eq!(page.contains("已启用 HTTP MCP"), enabled);
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[cfg(feature = "mcp-oauth")]
fn disclosure_oauth_config() -> memoswish_auth::oauth::OAuthConfig {
    memoswish_auth::oauth::OAuthConfig {
        enabled: true,
        issuer: "https://community.example.com".into(),
        public_base_url: "https://community.example.com".into(),
        mcp_resource: "https://community.example.com/mcp".into(),
        ..Default::default()
    }
}

#[cfg(feature = "mcp-oauth")]
#[tokio::test]
async fn mcp_oauth_disclosure_tracks_the_installed_authorization_service() {
    let cfg = Config { oauth: disclosure_oauth_config(), ..disclosure_config() };
    let dir = cfg.data_dir.clone();
    let st = AppState::assemble(cfg).await.unwrap();
    for enabled in [false, true] {
        let mut state = st.clone();
        if !enabled {
            state.oauth = None;
        }
        let (status, _, _) = get_raw(&state, "/.well-known/oauth-authorization-server").await;
        assert_eq!(status == StatusCode::OK, enabled);
        assert_eq!(legal_metadata(&state).await["service_facts"]["mcp_oauth_enabled"], enabled);
        let (_, _, page) = get_raw(&state, "/legal/terms").await;
        assert_eq!(page.contains("OAuth authorization are available."), enabled);
        assert_eq!(page.contains("及其 OAuth 授权"), enabled);
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn hosted_legacy_export_filters_members_and_full_export_preserves_standalone_privacy() {
    use memoswish_core::{Role, ids::new_id, repo::UserRecord};
    use memoswish_protocol::{DeploymentMode, LoginRequest, RegisterRequest, examples};

    let dir = std::env::temp_dir().join(format!("memoswish-legal-export-{}", new_id()));
    let privacy = sample_community_privacy();
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        privacy: privacy.clone(),
        legal: sample_community_legal_config("https://community.example.com"),
        seed_demo: false,
        ..Default::default()
    })
    .await
    .unwrap();
    // 直接预置已存在的工作区，沿用托管部署的实际登录、准入、学习和导出入口。
    let provisioner = memoswish_auth::AuthService::new(
        st.repo.clone(),
        memoswish_auth::AuthConfig {
            mode: DeploymentMode::MultiTenant,
            jwt_secret: "privacy-fixture-signing-key-32-bytes".into(),
            jwt_ttl_secs: 3600,
            registration_open: true,
            default_plan: "free".into(),
        },
    )
    .unwrap();
    provisioner
        .register(&RegisterRequest {
            email: "owner@example.com".into(),
            password: "fixture-password123".into(),
            display_name: "Owner".into(),
            tenant_name: None,
        })
        .await
        .unwrap();
    let owner = st.repo.find_user_by_email("owner@example.com").await.unwrap().unwrap();
    let member = UserRecord {
        id: new_id(),
        email: "learner@example.com".into(),
        display_name: "Learner".into(),
        role: Role::Learner,
        ..owner.clone()
    };
    st.repo.insert_user(&member).await.unwrap();
    let mut card = examples::sample_card();
    card.tts = None;
    card.bgm = None;
    st.repo
        .insert_deck_with_cards(&owner.tenant_id, &examples::sample_deck(), std::slice::from_ref(&card))
        .await
        .unwrap();

    let mut accounts = Vec::new();
    for user in [&owner, &member] {
        let root = st
            .services
            .auth
            .login_session(&LoginRequest { email: user.email.clone(), password: "fixture-password123".into() })
            .await
            .unwrap();
        let workspace = st.services.auth.select_session_workspace(&root.access_token, &user.tenant_id).await.unwrap();
        let token = &workspace.access_token;
        let mut revision = json!(0);
        for (kind, version, value) in [
            ("notice", privacy.notice_version.as_str(), ""),
            ("terms", privacy.terms_version.as_str(), ""),
            ("age", privacy.notice_version.as_str(), "eu-adult"),
        ] {
            let (status, state) = send(
                &st,
                "POST",
                "/v1/privacy/state",
                Some(token),
                json!({"expected_revision":revision,"kind":kind,"version":version,"decision":true,"value":value}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{state}");
            revision = state["revision"].clone();
        }
        let (status, page) = send(&st, "GET", "/v1/feed?limit=1", Some(token), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let item = &page["items"][0];
        assert_eq!(item["card"]["id"], card.id);
        let feedback = json!({
            "session_id":page["session_id"], "client_id":"export-test", "sent_at":page["generated_at"],
            "events":[{"event_id":new_id(),"delivery_id":item["delivery_id"],"card_id":card.id,
                "slot":item["slot"],"shown_at":page["generated_at"],"dwell_time_ms":9000,"loop_count":1,"swipe_velocity":0}]
        });
        let (status, ack) = send(&st, "POST", "/v1/feedback", Some(token), feedback).await;
        assert_eq!(status, StatusCode::OK, "{ack}");
        assert_eq!(ack["accepted"], 1);
        accounts.push((root, workspace));
    }

    let owner_token = &accounts[0].1.access_token;
    let principal = st.services.auth.authenticate(Some(owner_token)).await.unwrap();
    let api_token =
        st.services.auth.create_api_token(&principal, "Export", vec!["account:export".into()], None).await.unwrap();
    for (user_id, token) in
        [(&owner.id, owner_token), (&owner.id, &api_token.plaintext), (&member.id, &accounts[1].1.access_token)]
    {
        let (status, export) = send(&st, "GET", "/v1/account/export", Some(token), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{export}");
        assert_eq!(export["scope"], "member");
        assert_eq!(export["cards"][0]["id"], card.id);
        for table in ["memory_states", "feedback_events", "feed_sessions", "feed_deliveries"] {
            let rows = export[table].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{table}");
            assert_eq!(&rows[0]["user_id"], user_id, "{table}");
        }
    }

    let (member_root, member_workspace) = &accounts[1];
    let (status, _) = send(
        &st,
        "POST",
        "/v1/workspace/leave",
        Some(&member_workspace.access_token),
        json!({"confirmed_tenant_id":member.tenant_id}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let token = Some(member_root.access_token.as_str());
    let (status, export) = send(&st, "GET", "/v1/account/export/full", token, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{export}");
    assert_eq!(export["account"]["user_id"], member.id);
    assert_eq!(export["workspaces"], json!([]));
    let records = &export["privacy_records"][0];
    let decisions = records["account"][0]["body"].as_array().unwrap();
    for kind in ["notice", "terms", "age"] {
        assert!(decisions.iter().any(|record| record["kind"] == kind && record["decision"] == true), "{kind}");
    }
    assert_eq!(records["purposes"], json!([]));
    let (status, empty_export) = send(&st, "GET", "/v1/account/empty/export", token, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty_export.get("privacy_records").is_none());
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn legal_pages_disabled_by_default_leave_self_hosted_unaffected() {
    let dir = std::env::temp_dir().join(format!("memoswish-legal-off-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config { data_dir: dir.clone(), seed_demo: false, ..Default::default() }).await.unwrap();
    assert!(!st.config.legal.enabled);
    for path in ["/legal/terms", "/legal/privacy", "/legal/acceptable-use", "/legal/policy.json", "/legal/style.css"] {
        let (status, headers, body) = get_raw(&st, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} must be disabled by default");
        assert!(body.is_empty(), "{path} should not leak body when disabled");
        assert_eq!(headers.get(header::X_FRAME_OPTIONS).and_then(|v| v.to_str().ok()), Some("DENY"));
        assert_eq!(headers.get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()), Some("nosniff"));
        assert_eq!(headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
    }
    let (status, _, body) = get_raw(&st, "/v1/privacy/policy").await;
    assert_eq!(status, StatusCode::OK);
    let policy: memoswish_protocol::PrivacyPolicy = serde_json::from_str(&body).unwrap();
    assert!(!policy.hosted);
    assert!(policy.privacy_url.is_empty());
    assert!(policy.terms_url.is_empty());
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn legal_pages_and_privacy_metadata_serve_anonymously_with_subpath() {
    let dir = std::env::temp_dir().join(format!("memoswish-legal-subpath-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        privacy: sample_community_privacy(),
        legal: sample_community_legal_config("https://community.example.com/memoswish/"),
        ..Default::default()
    })
    .await
    .unwrap();

    // /v1/privacy/policy 匿名可读，且自动指向带子路径前缀的托管页面。
    let (status, headers, body) = get_raw(&st, "/v1/privacy/policy").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap().starts_with("application/json"));
    assert_eq!(headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
    let policy: memoswish_protocol::PrivacyPolicy = serde_json::from_str(&body).unwrap();
    assert!(policy.hosted);
    assert_eq!(policy.notice_version, "community-notice-2026-12");
    assert_eq!(policy.terms_version, "community-terms-2026-12");
    assert_eq!(policy.privacy_url, "https://community.example.com/memoswish/legal/privacy");
    assert_eq!(policy.terms_url, "https://community.example.com/memoswish/legal/terms");
    assert_eq!(policy.allowed_regions, vec!["eu-adult", "us-adult"]);

    // /legal/policy.json 匿名可读，提供三条页面链接、版本、运营者、保留期与诚实运行事实。
    let (status, headers, body) = get_raw(&st, "/legal/policy.json").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap().starts_with("application/json"));
    assert_eq!(headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
    let meta: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(meta["enabled"], true);
    assert_eq!(meta["hosted"], true);
    assert_eq!(meta["not_legal_advice"], true);
    assert_eq!(meta["public_base_url"], "https://community.example.com/memoswish");
    assert_eq!(meta["languages"], json!(["en", "zh-CN"]));
    assert_eq!(meta["effective_date"], "2026-12-06");
    assert_eq!(meta["versions"]["terms"], "community-terms-2026-12");
    assert_eq!(meta["versions"]["privacy_notice"], "community-notice-2026-12");
    assert_eq!(meta["versions"]["acceptable_use"], "community-aup-2026-12");
    assert_eq!(meta["urls"]["terms"], "https://community.example.com/memoswish/legal/terms");
    assert_eq!(meta["urls"]["privacy"], "https://community.example.com/memoswish/legal/privacy");
    assert_eq!(meta["urls"]["acceptable_use"], "https://community.example.com/memoswish/legal/acceptable-use");
    assert_eq!(meta["urls"]["privacy_policy_api"], "https://community.example.com/memoswish/v1/privacy/policy");
    assert_eq!(meta["urls"]["metadata"], "https://community.example.com/memoswish/legal/policy.json");
    assert_eq!(meta["operator"]["name"], "Example & Co <Maintainer>");
    assert_eq!(meta["operator"]["contact"], "maintainer@example.com");
    assert_eq!(meta["operator"]["report_contact"], "https://community.example.com/memoswish/report");
    assert_eq!(meta["operator"]["region"], "Germany (EU)");
    assert_eq!(meta["retention"]["backup_max_age_days"], 14);
    assert_eq!(meta["retention"]["access_log_days"], 14);
    assert_eq!(meta["retention"]["expired_auth_metadata_days"], 7);
    assert_eq!(meta["retention"]["erasure_target_days"], 30);
    assert_eq!(meta["retention"]["feed_page_receipt_hours"], 24);
    assert_eq!(meta["shutdown_notice_days"], 14);
    assert_eq!(meta["registration_open"], false);
    assert_eq!(meta["eligibility"]["age_verification_method"], "self_assertion");
    assert_eq!(
        meta["retention"]["operator_target_fields"],
        json!(["backup_max_age_days", "access_log_days", "expired_auth_metadata_days", "erasure_target_days"])
    );
    assert_eq!(meta["shutdown_notice_is_target"], true);
    assert_eq!(meta["service_facts"]["no_sla"], true);
    assert_eq!(meta["service_facts"]["learning_history_public"], false);
    assert_eq!(meta["service_facts"]["community_catalog_enabled"], false);
    assert_eq!(meta["service_facts"]["mcp_publication_approval_enabled"], false);
    assert_eq!(meta["service_facts"]["moderation_audit_enabled"], false);
    assert!(meta["service_facts"]["public_deck_license"].is_null());
    assert_eq!(meta["service_facts"]["source_code_license"], "Apache-2.0");
    assert_eq!(meta["service_facts"]["password_reset_email_enabled"], false);
    assert_eq!(meta["service_facts"]["external_ai_enabled"], false);
    assert_eq!(meta["service_facts"]["external_tts_enabled"], false);
    assert_eq!(meta["service_facts"]["diagnostic_forwarding_enabled"], false);
    assert_eq!(meta["service_facts"]["oidc_enabled"], false);

    // 三份双语 HTML 页面均可匿名读取、带严格安全头、遵守子路径且正确转义配置。
    for (path, canonical, version, en_marker, zh_marker) in [
        (
            "/legal/terms",
            "https://community.example.com/memoswish/legal/terms",
            "community-terms-2026-12",
            "Terms of Use",
            "服务条款",
        ),
        (
            "/legal/privacy",
            "https://community.example.com/memoswish/legal/privacy",
            "community-notice-2026-12",
            "Privacy Notice",
            "隐私告知",
        ),
        (
            "/legal/acceptable-use",
            "https://community.example.com/memoswish/legal/acceptable-use",
            "community-aup-2026-12",
            "Acceptable Use Policy",
            "可接受使用政策",
        ),
    ] {
        let (status, headers, html) = get_raw(&st, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("text/html; charset=utf-8"));
        assert_eq!(headers.get(header::X_FRAME_OPTIONS).and_then(|v| v.to_str().ok()), Some("DENY"));
        assert_eq!(headers.get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()), Some("nosniff"));
        assert_eq!(headers.get(header::REFERRER_POLICY).and_then(|v| v.to_str().ok()), Some("no-referrer"));
        assert_eq!(headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
        let csp = headers.get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()).unwrap();
        assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
        assert!(html.contains("id=\"en\" lang=\"en\"") && html.contains("id=\"zh\" lang=\"zh-CN\""));
        assert!(html.contains(en_marker) && html.contains(zh_marker));
        assert!(html.contains(version));
        assert!(html.contains(&format!("href=\"{canonical}\"")));
        assert!(html.contains("href=\"/memoswish/legal/style.css\""));
        assert!(html.contains("href=\"/memoswish/legal/privacy\""));
        assert!(html.contains("href=\"/memoswish/legal/terms\""));
        assert!(html.contains("href=\"/memoswish/legal/acceptable-use\""));
        assert!(html.contains("href=\"/memoswish/legal/policy.json\""));
        assert!(html.contains("Example &amp; Co &lt;Maintainer&gt;"));
        assert!(!html.contains("<Maintainer>"), "HTML must escape operator_name");
        assert!(html.contains("not legal advice") && html.contains("不构成法律意见"));
        assert!(html.contains("href=\"mailto:maintainer@example.com\""));
        assert!(html.contains("href=\"https://community.example.com/memoswish/report\""));
        assert!(!html.contains("mailto:https:"));
        for unsupported in ["公开社区预览", "离线", "offline TTS", "/oauth/revoke"] {
            assert!(!html.contains(unsupported), "{path} advertised {unsupported}");
        }
    }

    // 核对各页面核心诚实声明。
    let (_, _, terms_html) = get_raw(&st, "/legal/terms").await;
    assert!(terms_html.contains("no uptime guarantee or service-level agreement"));
    assert!(
        terms_html.contains("free to use and run by one maintainer")
            && terms_html.contains("免费开放，由一位维护者运营")
    );
    assert!(
        terms_html.contains("sends no email verification or password-reset messages")
            && terms_html.contains("不发送邮箱验证或密码重置邮件")
    );
    assert!(terms_html.contains("No external provider is configured"));
    assert!(terms_html.contains("Self-service registration is closed.") && terms_html.contains("自助注册未开放"));
    assert!(
        terms_html.contains("adult in a supported region (eu-adult, us-adult)") && terms_html.contains("地区名单核对")
    );
    assert!(terms_html.contains("never public") && terms_html.contains("绝不公开"));
    assert!(terms_html.contains("14 days") && terms_html.contains("14 天"));
    assert!(terms_html.contains("/v1/account/export/full") && terms_html.contains("/v1/account/close"));

    let (_, _, privacy_html) = get_raw(&st, "/legal/privacy").await;
    assert!(privacy_html.contains("Anonymous browsing") && privacy_html.contains("匿名浏览"));
    assert!(
        privacy_html.contains("cannot export another learner’s records") && privacy_html.contains("无法导出其他学习者")
    );
    assert!(!privacy_html.contains("<code>GET /v1/account/export</code>"));
    assert!(privacy_html.contains("24 hours") && privacy_html.contains("24 小时"));
    assert!(privacy_html.contains("30 days") && privacy_html.contains("30 天"));
    for (en, zh) in [
        ("operator targets", "运营目标"),
        ("run and monitor cleanup", "运行并监控清理任务"),
        ("rotate logs", "轮转日志"),
        ("expire snapshots and external copies", "清除到期快照和外部副本"),
        ("replay and verify recorded post-snapshot deletions", "重放并验证快照之后的删除"),
    ] {
        assert!(privacy_html.contains(en) && privacy_html.contains(zh));
    }
    for page in [&terms_html, &privacy_html] {
        for start in ["<section id=\"en\"", "<section id=\"zh\""] {
            let (_, section) = page.split_once(start).unwrap();
            let section = section.split_once("</section>").unwrap().0;
            for instruction in [
                "GET /v1/account/access/{kind}",
                "DELETE /v1/account/access/sessions/{id}",
                "DELETE /v1/account/access/api-tokens/{id}?tenant_id={tenant_id}",
                "DELETE /v1/account/access/grants/{id}?tenant_id={tenant_id}",
                "GET /v1/account/export/full",
                "confirmed_tenant_id",
                "confirmed_user_id",
                "confirmed_exclusive_workspaces",
            ] {
                assert!(section.contains(&format!("<code>{instruction}</code>")), "{instruction}");
            }
            assert!(!section.contains("/v1/account/empty/export"));
        }
        assert!(page.contains("even if you do not belong to any workspace") && page.contains("没有工作区的账户也可"));
        assert_eq!(page.matches("<code>AccountExport</code>").count(), 2);
        assert!(
            page.contains("Owners, Admins, Editors, and Learners") && page.contains("Owner、Admin、Editor、Learner")
        );
        assert!(page.contains("Draft rows are filtered") && page.contains("过滤草稿记录"));
        assert!(page.contains("including assets used only in drafts") && page.contains("含仅在草稿中使用的资产"));
    }

    let (_, _, aup_html) = get_raw(&st, "/legal/acceptable-use").await;
    assert!(aup_html.contains("https://community.example.com/memoswish/report"));
    assert!(aup_html.contains("copyright complaints") && aup_html.contains("投诉侵权"));
    assert!(!aup_html.contains("audit log") && !aup_html.contains("审计记录"));
    assert!(aup_html.contains("If access restrictions prevent") && aup_html.contains("如访问受限导致无法"));

    let (status, headers, css) = get_raw(&st, "/legal/style.css").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("text/css; charset=utf-8"));
    assert!(css.contains("prefers-color-scheme: dark"));

    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn nonhosted_notices_reflect_smtp_ai_and_speech_configuration() {
    let dir = std::env::temp_dir().join(format!("memoswish-legal-nonhosted-{}", memoswish_core::ids::new_id()));
    let mut privacy = sample_community_privacy();
    privacy.hosted = false;
    privacy.purpose_versions.insert("external_ai".into(), "ai-v1".into());
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        privacy,
        legal: crate::LegalPagesConfig {
            operator_contact: "operator+privacy@example.com".into(),
            report_contact: "https://community.example.com/contact/report@operator".into(),
            ..sample_community_legal_config("https://community.example.com")
        },
        smtp: crate::password_mail::SmtpConfig {
            host: "smtp.example.com".into(),
            from: "sender@example.com".into(),
            ..Default::default()
        },
        ai: memoswish_content::AiExplainConfig {
            base_url: Some("https://ai.example.com/v1".into()),
            api_key: Some("synthetic-test-key".into()),
            ..Default::default()
        },
        tts: crate::config::TtsConfig {
            http: vec![memoswish_media::tts::http::HttpTtsConfig {
                endpoint: "https://speech.example.com/v1".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    })
    .await
    .unwrap();
    let (status, _, body) = get_raw(&st, "/legal/policy.json").await;
    assert_eq!(status, StatusCode::OK);
    let meta: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(meta["hosted"], false);
    assert!(meta["eligibility"].is_null());
    assert_eq!(meta["registration_open"], true);
    for key in ["password_reset_email_enabled", "external_ai_provider_configured", "external_tts_provider_configured"] {
        assert_eq!(meta["service_facts"][key], true, "{key}");
    }
    assert_eq!(meta["service_facts"]["external_ai_enabled"], false);
    assert_eq!(meta["service_facts"]["external_tts_enabled"], false);
    let (_, _, privacy) = get_raw(&st, "/legal/privacy").await;
    assert_eq!(privacy.matches("<code>GET /v1/account/export</code>").count(), 2);
    assert!(privacy.contains("other members’ FSRS state") && privacy.contains("其他成员的 FSRS 状态"));
    for path in ["/legal/terms", "/legal/privacy"] {
        let (_, _, page) = get_raw(&st, path).await;
        assert!(
            !page.contains("free to use and run by one maintainer") && !page.contains("免费开放，由一位维护者运营")
        );
        assert!(page.contains("Self-service registration is open.") && page.contains("自助注册已开放"));
        assert!(page.contains("uses configured SMTP") && page.contains("使用已配置的 SMTP"));
        assert!(
            page.contains("does not enable transfers for this function") && page.contains("未启用该功能的数据外发")
        );
        assert!(page.contains("required privacy purpose is not configured") && page.contains("未配置此隐私用途"));
        assert!(page.contains("mailto:operator%2Bprivacy@example.com"));
        assert!(page.contains("href=\"https://community.example.com/contact/report@operator\""));
        for secret_or_unsupported in [
            "synthetic-test-key",
            "ai.example.com",
            "speech.example.com",
            "smtp.example.com",
            "eu-adult",
            "us-adult",
            "offline TTS",
            "离线",
        ] {
            assert!(!page.contains(secret_or_unsupported), "{path} disclosed {secret_or_unsupported}");
            assert!(!body.contains(secret_or_unsupported));
        }
    }
    assert!(!privacy.contains("can send selected card text") && !privacy.contains("发送选定的卡片文本"));
    assert!(!privacy.contains("can send text to the configured speech engine"));
    assert!(!privacy.contains("向配置的语音引擎发送文本"));
    let mut disabled = st.clone();
    let configured_mail = st.password_mail.clone().unwrap();
    disabled.services.auth = st.services.auth.clone().with_password_lifecycle(false, Some(configured_mail));
    assert_eq!(legal_metadata(&disabled).await["service_facts"]["password_reset_email_enabled"], false);
    let (_, _, notice) = get_raw(&disabled, "/legal/privacy").await;
    assert!(notice.contains("sends no email verification or password-reset messages"));
    assert!(notice.contains("不发送邮箱验证或密码重置邮件"));
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn community_notices_follow_capabilities_installed_by_the_router() {
    let cfg = disclosure_config();
    #[cfg(feature = "mcp-oauth")]
    let cfg = Config { oauth: disclosure_oauth_config(), ..cfg };
    let dir = cfg.data_dir.clone();
    let st = AppState::build(cfg).await.unwrap();
    for (catalog, approval, audit, mcp_http, mcp_oauth) in [
        (false, true, true, true, true),
        (true, false, false, true, true),
        (true, true, false, true, true),
        (true, false, true, true, true),
        (true, true, true, false, true),
        (true, true, true, true, false),
    ] {
        let mut state = st.clone();
        std::sync::Arc::make_mut(&mut state.config).mcp.http_enabled = mcp_http;
        #[cfg(feature = "mcp-oauth")]
        if !mcp_oauth {
            state.oauth = None;
        }
        let approval_available = catalog && approval && mcp_http && mcp_oauth && cfg!(feature = "mcp-oauth");
        let router = crate::auth_defenses::test_router(state).layer(axum::Extension(crate::legal::CommunityNotices {
            catalog,
            mcp_publication_approval: approval,
            moderation_audit: audit,
        }));
        let (_, _, terms) = get_raw_from(router.clone(), "/legal/terms").await;
        let (_, _, privacy) = get_raw_from(router.clone(), "/legal/privacy").await;
        let (_, _, aup) = get_raw_from(router.clone(), "/legal/acceptable-use").await;
        let (_, _, metadata) = get_raw_from(router, "/legal/policy.json").await;
        for (document, english, chinese, expected) in [
            (&terms, "already-published workspace cards", "工作区内已发布的卡片", catalog),
            (&terms, "approval in the browser or App", "在浏览器或 App 中批准", approval_available),
            (&terms, "all included material", "所含全部素材", true),
            (&terms, "Public publishing is closed", "公开发布尚未开放", !catalog),
            (&privacy, "Public community previews", "公开社区预览", catalog),
            (&privacy, "closing the author's account withdraws", "作者销户会停止", catalog),
            (&aup, "all included material", "所含全部素材", true),
            (&aup, "If public publishing opens", "公开发布开放后", !catalog),
            (&aup, "record operator actions in an audit log", "处置动作写入审计记录", catalog && audit),
        ] {
            assert_eq!(document.contains(english), expected, "{english}");
            assert_eq!(document.contains(chinese), expected, "{chinese}");
        }
        let metadata: Value = serde_json::from_str(&metadata).unwrap();
        assert_eq!(metadata["service_facts"]["community_catalog_enabled"], catalog);
        assert_eq!(metadata["service_facts"]["public_deck_license"], json!(catalog.then_some("CC-BY-SA-4.0")));
        assert_eq!(metadata["service_facts"]["mcp_publication_approval_enabled"], approval_available);
        assert_eq!(metadata["service_facts"]["moderation_audit_enabled"], catalog && audit);
    }
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[tokio::test]
async fn legal_pages_root_base_url_uses_root_relative_paths() {
    let dir = std::env::temp_dir().join(format!("memoswish-legal-root-{}", memoswish_core::ids::new_id()));
    let st = AppState::build(Config {
        data_dir: dir.clone(),
        mode: memoswish_protocol::DeploymentMode::MultiTenant,
        seed_demo: false,
        privacy: sample_community_privacy(),
        legal: sample_community_legal_config("https://community.example.com"),
        ..Default::default()
    })
    .await
    .unwrap();
    let (_, _, terms_html) = get_raw(&st, "/legal/terms").await;
    assert!(terms_html.contains("href=\"/legal/style.css\""));
    assert!(terms_html.contains("href=\"/legal/privacy\""));
    assert!(!terms_html.contains("href=\"//legal/"));
    assert!(terms_html.contains("href=\"https://community.example.com/legal/terms\""));
    let (_, _, policy_body) = get_raw(&st, "/v1/privacy/policy").await;
    let policy: memoswish_protocol::PrivacyPolicy = serde_json::from_str(&policy_body).unwrap();
    assert_eq!(policy.privacy_url, "https://community.example.com/legal/privacy");
    assert_eq!(policy.terms_url, "https://community.example.com/legal/terms");
    crate::runtime::cleanup_test_app(dir, &[&st]).await;
}

#[test]
fn legal_pages_require_multi_tenant_even_without_hosted_privacy() {
    use memoswish_protocol::DeploymentMode;

    let mut cfg = Config {
        mode: DeploymentMode::SingleUser,
        privacy: memoswish_protocol::PrivacyPolicy { hosted: false, ..sample_community_privacy() },
        legal: sample_community_legal_config("https://community.example.com"),
        ..Default::default()
    };
    let error = cfg.validate().unwrap_err();
    assert_eq!(error.to_string(), "legal.enabled requires mode = \"multi_tenant\"");
    cfg.mode = DeploymentMode::MultiTenant;
    cfg.validate().unwrap();
}

#[test]
fn legal_config_env_layering_validation_and_redaction() {
    // 1. 通过 TOML + 环境变量全量覆盖解析并校验通过。
    let base_toml = r#"
mode = "multi_tenant"
[privacy]
hosted = true
notice_version = "community-notice-2026-12"
terms_version = "community-terms-2026-12"
allowed_regions = ["eu-adult"]
"#;
    let vars = std::collections::HashMap::from([
        ("MEMOSWISH_LEGAL_ENABLED", "true"),
        ("MEMOSWISH_LEGAL_PUBLIC_BASE_URL", "https://community.example.com/memoswish"),
        ("MEMOSWISH_LEGAL_ACCEPTABLE_USE_VERSION", "community-aup-2026-12"),
        ("MEMOSWISH_LEGAL_EFFECTIVE_DATE", "2026-12-06"),
        ("MEMOSWISH_LEGAL_OPERATOR_NAME", "Example Maintainer"),
        ("MEMOSWISH_LEGAL_OPERATOR_CONTACT", "maintainer@example.com"),
        ("MEMOSWISH_LEGAL_REPORT_CONTACT", "reports@example.com"),
        ("MEMOSWISH_LEGAL_SERVICE_REGION", "Germany (EU)"),
        ("MEMOSWISH_LEGAL_SHUTDOWN_NOTICE_DAYS", "14"),
        ("MEMOSWISH_LEGAL_BACKUP_MAX_AGE_DAYS", "14"),
        ("MEMOSWISH_LEGAL_ACCESS_LOG_DAYS", "14"),
        ("MEMOSWISH_LEGAL_EXPIRED_AUTH_METADATA_DAYS", "7"),
        ("MEMOSWISH_LEGAL_ERASURE_TARGET_DAYS", "30"),
    ]);
    let cfg = Config::parse_with_env(base_toml, &|k| vars.get(k).map(|v| (*v).to_string())).unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.effective_privacy_policy().privacy_url, "https://community.example.com/memoswish/legal/privacy");
    assert_eq!(cfg.effective_privacy_policy().terms_url, "https://community.example.com/memoswish/legal/terms");

    // 显式填写与基址一致的 privacy_url/terms_url 允许通过；不一致则拒绝。
    let mut matching = cfg.clone();
    matching.privacy.privacy_url = "https://community.example.com/memoswish/legal/privacy".into();
    matching.privacy.terms_url = "https://community.example.com/memoswish/legal/terms".into();
    matching.legal.report_contact = "HTTPS://community.example.com/contact".into();
    matching.validate().unwrap();
    let mut mismatched = cfg.clone();
    mismatched.privacy.privacy_url = "https://other.example.com/privacy".into();
    assert!(mismatched.validate().is_err());

    // 2. 非法配置必须被拒绝。
    let cases: [fn(&mut Config); 22] = [
        |c| c.legal.public_base_url = "http://community.example.com/memoswish".into(),
        |c| c.legal.public_base_url = "https://user:secret@community.example.com".into(),
        |c| c.legal.public_base_url = "https://community.example.com/memoswish?x=1".into(),
        |c| c.legal.public_base_url = "https://community.example.com/memoswish#frag".into(),
        |c| c.legal.public_base_url = "https://community.example.com//memoswish".into(),
        |c| c.legal.public_base_url = "https://community.example.com/a/../b".into(),
        |c| c.legal.acceptable_use_version.clear(),
        |c| c.legal.effective_date = "2026-02-30".into(),
        |c| c.legal.effective_date = "2026/12/06".into(),
        |c| c.legal.operator_name = "{{OPERATOR}}".into(),
        |c| c.legal.operator_name = "replace-me".into(),
        |c| c.legal.operator_contact = "javascript:alert(1)".into(),
        |c| c.legal.operator_contact = "http://community.example.com/contact".into(),
        |c| c.legal.report_contact = "not-an-email".into(),
        |c| c.legal.service_region.clear(),
        |c| c.legal.shutdown_notice_days = 0,
        |c| c.legal.shutdown_notice_days = 366,
        |c| c.legal.retention.backup_max_age_days = 0,
        |c| c.legal.retention.access_log_days = 0,
        |c| c.legal.retention.expired_auth_metadata_days = 0,
        |c| c.legal.retention.erasure_target_days = 0,
        |c| c.legal.retention.erasure_target_days = 366,
    ];
    for mutate in cases {
        let mut invalid = cfg.clone();
        mutate(&mut invalid);
        assert!(invalid.validate().is_err(), "expected invalid legal config to fail validation");
    }
    for invalid_contact in [
        "https://user:SYNTHETIC_SECRET@community.example.com/contact",
        "https://user@community.example.com/contact",
        "https://@community.example.com/contact",
        "https://community.example.com/contact?token=SYNTHETIC_SECRET",
        "https://community.example.com/contact#SYNTHETIC_SECRET",
        "https://community.example.com/contact?",
        "https://community.example.com/contact#",
        "mailto:operator@example.com",
        "operator@example.com?subject=SYNTHETIC_SECRET",
        "operator@example.com#SYNTHETIC_SECRET",
        "operator,SYNTHETIC_SECRET@example.com",
        "operator@example.com/contact",
        "operator..privacy@example.com",
        "operator@-example.com",
    ] {
        for field in ["operator_contact", "report_contact"] {
            let mut invalid = cfg.clone();
            match field {
                "operator_contact" => invalid.legal.operator_contact = invalid_contact.into(),
                _ => invalid.legal.report_contact = invalid_contact.into(),
            }
            let err = invalid.validate().unwrap_err().to_string();
            assert!(err.starts_with(&format!("legal.{field} must be a valid email address")));
            assert!(!err.contains("SYNTHETIC_SECRET"));
            assert!(!toml::to_string(&invalid.redacted()).unwrap().contains(invalid_contact));
        }
    }

    // 3. 未知键与凭据 URL 脱敏。
    let err = Config::parse_with_env("[legal]\nunknown_key = 'SYNTHETIC_SECRET'\n", &|_| None).unwrap_err();
    assert!(!format!("{err:#?}").contains("SYNTHETIC_SECRET"));
    let mut cred = Config::default();
    cred.legal.public_base_url = "https://user:SYNTHETIC_SECRET@community.example.com".into();
    assert!(!toml::to_string(&cred.redacted()).unwrap().contains("SYNTHETIC_SECRET"));
}
