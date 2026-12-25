use super::*;
use axum::{Extension, extract::ConnectInfo};
use std::net::SocketAddr;

async fn state(config: Config) -> AppState {
    AppState::build(Config {
        data_dir: std::env::temp_dir().join(format!("memoswish-signup-{}", memoswish_core::ids::new_id())),
        seed_demo: false,
        ..config
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn signup_source_budget_uses_the_trusted_client_address_on_registration_and_login() {
    let st = state(Config {
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        proxy_trust: crate::ProxyTrust {
            trusted_peers: vec!["192.0.2.10".parse().unwrap()],
            normalized_header: Some("x-real-ip".into()),
        },
        admission: crate::AdmissionConfig {
            password_source_burst: 1,
            password_source_refill_secs: 30,
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let router = crate::api::router(st.clone());
    let with_peer = |peer: &str| router.clone().layer(Extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap())));
    let from_proxy = with_peer("192.0.2.10:1000");
    let direct = with_peer("192.0.2.20:1000");
    let attempt = |path: &str, name: &str, client: &str| {
        let mut req = post_json(
            path,
            &json!({"email":format!("{name}@example.com"),"password":"synthetic-password","display_name":"Example"}),
            None,
        );
        req.headers_mut().insert("x-real-ip", client.parse().unwrap());
        req
    };
    let register = "/v1/auth/sessions/register";
    let login = "/v1/auth/sessions";
    let signup = send(&from_proxy, attempt(register, "first", "192.0.2.1")).await;
    assert!(signup.0.is_success(), "{signup:?}");
    let (status, headers, body) = send(&from_proxy, attempt(login, "first", "192.0.2.1")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers[header::RETRY_AFTER], "30");
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "quota_exceeded");
    assert_eq!(send(&from_proxy, attempt(register, "second", "192.0.2.1")).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(send(&from_proxy, attempt(login, "first", "192.0.2.2")).await.0, StatusCode::OK);
    assert_eq!(send(&direct, attempt(login, "first", "192.0.2.1")).await.0, StatusCode::OK);
    assert_eq!(send(&direct, attempt(login, "first", "192.0.2.2")).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert!(st.repo.account_by_email("second@example.com").await.unwrap().is_none());
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_server_info_reports_the_effective_registration_availability() {
    for (mode, configured, expected) in [
        (DeploymentMode::SingleUser, true, false),
        (DeploymentMode::MultiTenant, false, false),
        (DeploymentMode::MultiTenant, true, true),
    ] {
        let st = state(Config { mode, registration_open: configured, ..Default::default() }).await;
        let router = crate::auth_defenses::test_router(st.clone());
        let (status, _, body) = send(&router, get("/v1/server-info")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["registration_open"], expected);
        crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
    }
}

async fn account(st: &AppState) -> memoswish_protocol::AuthResponse {
    st.services
        .auth
        .register(&memoswish_protocol::RegisterRequest {
            email: "importer@example.com".into(),
            password: "synthetic-password".into(),
            display_name: "Example".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap()
}

fn assert_storage_quota(status: StatusCode, body: &[u8]) {
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{}", String::from_utf8_lossy(body));
    assert_eq!(
        serde_json::from_slice::<Value>(body).unwrap(),
        json!({"code":"storage_quota_exceeded","message":"workspace storage quota exceeded"})
    );
}

#[tokio::test]
async fn signup_storage_quota_rejects_import_before_database_acceptance() {
    let st = state(Config {
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        tenant_import_quota_bytes: 1,
        ..Default::default()
    })
    .await;
    let registered = account(&st).await;
    let token = &registered.access_token;
    let router = crate::auth_defenses::test_router(st.clone());
    let pack = serde_json::to_value(memoswish_protocol::examples::sample_deck_pack()).unwrap();
    let (status, _, body) = send(&router, post_json("/v1/decks/import", &pack, Some(token))).await;
    assert_storage_quota(status, &body);
    assert!(st.repo.pending_imports(None).await.unwrap().is_empty());
    assert!(st.repo.list_decks(&registered.user.tenant_id).await.unwrap().is_empty());
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_asset_quota_returns_the_same_error_after_import_replay() {
    let _permit = APKG_TEST.lock().await;
    let st = state(Config {
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        tenant_asset_quota_bytes: 1,
        ..Default::default()
    })
    .await;
    let registered = account(&st).await;
    let tenant = &registered.user.tenant_id;
    let database = apkg_support::database("basic", "<img src='x.png'>\x1fBack", &[0]).await;
    let archive = apkg_support::zip(vec![
        ("collection.anki2", database),
        ("media", br#"{"0":"x.png"}"#.to_vec()),
        ("0", b"\x89PNG\r\n\x1a\n".to_vec()),
    ]);
    let router = crate::auth_defenses::test_router(st.clone());
    for _ in 0..2 {
        let req = Request::post("/v1/decks/import/apkg")
            .header(header::AUTHORIZATION, format!("Bearer {}", registered.access_token))
            .header("Idempotency-Key", "storage-quota-regression")
            .body(Body::from(archive.clone()))
            .unwrap();
        let (status, _, body) = send(&router, req).await;
        assert_storage_quota(status, &body);
    }
    assert!(st.repo.list_decks(tenant).await.unwrap().is_empty());
    assert!(st.repo.pending_imports(None).await.unwrap().is_empty());
    assert!(st.store.list_prefix(&format!("tenants/{tenant}/")).await.unwrap().is_empty());
    assert_eq!(st.repo.held_import_usage(tenant, &memoswish_auth::quota::current_period()).await.unwrap(), 0);
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_media_quota_reclaims_staged_bgm_and_speech_after_rejection() {
    use base64::Engine;
    use memoswish_core::CoreError;

    let limit = 128 * 1024;
    let st = state(Config {
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        tenant_asset_quota_bytes: limit,
        tts: crate::TtsConfig { default_engine: "placeholder".into(), ..Default::default() },
        ..Default::default()
    })
    .await;
    let registered = account(&st).await;
    let principal = st.services.auth.authenticate(Some(&registered.access_token)).await.unwrap();
    let tenant = &principal.tenant_id;
    let key = format!("{}imports/full.dat", principal.asset_prefix());
    st.store.put(&key, vec![0; limit as usize], "application/octet-stream").await.unwrap();

    let wav = memoswish_media::wav::encode_wav(&[0.0; 800], 8000);
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let upload = || {
        st.services.upload_bgm(
            &principal,
            memoswish_application::BgmUpload {
                provenance: None,
                expected_revision: None,
                title: "Example",
                moods: vec![],
                energy: 0.5,
                bpm: 120,
                audio_base64: &encoded,
                license: "CC0",
            },
        )
    };
    let options = memoswish_media::SynthesizeOptions::default();
    let speak = || st.services.media.synthesize(&principal, "Example", "en", &options);
    assert!(matches!(upload().await, Err(CoreError::StorageQuotaExceeded)));
    assert!(matches!(speak().await, Err(CoreError::StorageQuotaExceeded)));

    let db =
        memoswish_storage::sqlite::SqliteRepository::open_runtime_with_max_connections(&st.config.database_url(), 1)
            .await
            .unwrap();
    for table in ["bgm_publications", "tts_syntheses"] {
        let audio: i64 =
            sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE tenant_id=$1 AND audio IS NOT NULL"))
                .bind(tenant)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(audio, 0);
    }
    let unresolved: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM managed_object_writes WHERE tenant_id=$1 AND outcome='uncertain'")
            .bind(tenant)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(unresolved, 0);
    db.pool().close().await;

    st.store.delete(&key).await.unwrap();
    assert!(upload().await.is_ok());
    assert!(speak().await.is_ok());
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_mcp_tts_quota_receipt_survives_polling_and_replay() {
    use std::time::Duration;

    let limit = 128 * 1024;
    let st = state(Config {
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        tenant_asset_quota_bytes: limit,
        tts: crate::TtsConfig { default_engine: "placeholder".into(), ..Default::default() },
        ..Default::default()
    })
    .await;
    let registered = account(&st).await;
    let principal = st.services.auth.authenticate(Some(&registered.access_token)).await.unwrap();
    let key = format!("{}imports/full.dat", principal.asset_prefix());
    st.store.put(&key, vec![0; limit as usize], "application/octet-stream").await.unwrap();
    let deck = memoswish_protocol::examples::sample_deck();
    let mut card = memoswish_protocol::examples::sample_card();
    card.tts = None;
    st.repo.insert_deck_with_cards(&principal.tenant_id, &deck, std::slice::from_ref(&card)).await.unwrap();

    let router = crate::auth_defenses::test_router(st.clone());
    let call = |name: &str, arguments: Value| {
        let router = &router;
        let request =
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let request = post_json("/mcp", &request, Some(&registered.access_token));
        async move {
            let (status, _, body) = send(router, request).await;
            assert_eq!(status, StatusCode::OK);
            let response: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(response["result"]["isError"], false, "{response}");
            response["result"]["structuredContent"].clone()
        }
    };
    let poll = |request_id: &'static str| async move {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let status = call("tts_submission_status", json!({"request_id":request_id})).await;
                if status["complete"] == true {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("TTS submission did not reach a terminal receipt")
    };

    let args = |request_id| json!({"request_id":request_id,"card_ids":[card.id],"options":{"text":"Example"}});
    let accepted = call("tts_submit", args("mcp-full")).await;
    assert_eq!(accepted["complete"], false);
    assert!(accepted["items"][0].get("receipt").is_none());
    let failed = poll("mcp-full").await;
    let item = &accepted["items"][0];
    assert_eq!(
        failed["items"][0]["receipt"],
        json!({"item_id":item["item_id"],"card_id":card.id,"expected_revision":card.revision,
            "disposition":"failed","error_code":"storage_quota_exceeded"})
    );

    st.store.delete(&key).await.unwrap();
    assert_eq!(call("tts_submit", args("mcp-full")).await, failed);
    call("tts_submit", args("mcp-space-freed")).await;
    let succeeded = poll("mcp-space-freed").await;
    let receipt = &succeeded["items"][0]["receipt"];
    assert_eq!(receipt["disposition"], "attached", "{receipt}");
    assert!(receipt.get("error_code").is_none());
    assert_eq!(poll("mcp-full").await, failed);
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

fn consent() -> Value {
    json!({"notice_version":"notice-v1","terms_version":"terms-v1","adult_region":"example-region"})
}

fn signup_body(email: &str) -> Value {
    json!({"email":email,"password":"synthetic-password","display_name":"Learner"})
}

fn field<'a>(html: &'a str, name: &str) -> &'a str {
    html.split_once(&format!("name=\"{name}\" value=\"")).unwrap().1.split('"').next().unwrap()
}

fn cookie_pair(headers: &axum::http::HeaderMap) -> &str {
    headers[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap()
}

fn web_signup(path: &str, cookie: Option<&str>, csrf: &str, changes: &[(&str, &str)]) -> Request<Body> {
    let mut form = std::collections::BTreeMap::from([
        ("csrf", csrf),
        ("email", "browser@example.com"),
        ("password", "synthetic-password"),
        ("confirm_password", "synthetic-password"),
        ("display_name", "Learner <script>"),
        ("agree", "yes"),
        ("adult", "yes"),
        ("adult_region", "example-region"),
        ("notice_version", "notice-v1"),
        ("terms_version", "terms-v1"),
    ]);
    form.extend(changes.iter().copied());
    let encoded = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
    let mut req = Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    req.body(Body::from(encoded)).unwrap()
}

async fn read_privacy(app: &axum::Router, token: &str) -> Value {
    let request = Request::get("/v1/privacy/state")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_slice(&body).unwrap()
}

fn assert_new_privacy(privacy: Value) {
    assert_eq!(privacy["revision"], 3);
    assert_eq!(privacy["purpose_records"], json!([]));
    let actual = privacy["account_records"].as_array().unwrap();
    assert_eq!(actual.len(), 3);
    for (record, (kind, version, value)) in actual.iter().zip([
        ("age", "notice-v1", "example-region"),
        ("notice", "notice-v1", ""),
        ("terms", "terms-v1", ""),
    ]) {
        let timestamp = record["recorded_at"].as_i64().unwrap();
        assert!(timestamp > 0);
        assert_eq!(
            *record,
            json!({"kind":kind,"version":version,"value":value,"decision":true,"recorded_at":timestamp,"evidence":"self_assertion"})
        );
    }
}

async fn hosted_signup_contracts(database_url: Option<String>) {
    let mut st = state(Config {
        database_url: database_url.or_else(|| Some("sqlite::memory:".into())),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        ..Default::default()
    })
    .await;
    let old_app = crate::auth_defenses::test_router(st.clone());
    let (status, _, body) =
        send(&old_app, post_json("/v1/auth/register", &signup_body("existing@example.com"), None)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let old_token = body["access_token"].as_str().unwrap();
    assert_eq!(read_privacy(&old_app, old_token).await["revision"], 0);
    let mut legacy = signup_body("nonhosted@example.com");
    legacy["consent"] = json!({"terms_version":"irrelevant"});
    let (status, _, body) = send(&old_app, post_json("/v1/auth/register", &legacy, None)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(read_privacy(&old_app, body["access_token"].as_str().unwrap()).await["account_records"], json!([]));

    let policy = memoswish_protocol::examples::sample_privacy_policy();
    st.repo.privacy_install_policy(&policy).await.unwrap();
    st.services.auth = st.services.auth.with_privacy_policy(policy.clone()).unwrap();
    let app = crate::auth_defenses::test_router(st.clone());
    let (status, _, body) = send(&app, get("/v1/server-info")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["registration_open"], true);
    let (status, _, _) = send(&app, post_json("/v1/auth/login", &signup_body("existing@example.com"), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read_privacy(&app, old_token).await["revision"], 0);
    let feed = Request::get("/v1/feed")
        .header(header::AUTHORIZATION, format!("Bearer {old_token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, feed).await.0, StatusCode::FORBIDDEN);

    for (route, email) in
        [("/v1/auth/register", "jwt@example.com"), ("/v1/auth/sessions/register", "opaque@example.com")]
    {
        let mut payload = signup_body(email);
        let error = |body: &[u8]| {
            let data: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(data["code"], "registration_policy_required");
            assert!(data["message"].as_str().unwrap().contains("GET /v1/privacy/policy"));
        };
        let (status, _, body) = send(&app, post_json(route, &payload, None)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        error(&body);
        for (name, value) in [("notice_version", "old"), ("terms_version", "old"), ("notice_version", "")] {
            payload["consent"] = consent();
            payload["consent"][name] = json!(value);
            let (status, _, body) = send(&app, post_json(route, &payload, None)).await;
            assert_eq!(status, StatusCode::CONFLICT);
            error(&body);
        }
        payload["consent"] = consent();
        payload["consent"]["adult_region"] = json!("underage");
        assert_eq!(send(&app, post_json(route, &payload, None)).await.0, StatusCode::BAD_REQUEST);
        assert!(st.repo.account_by_email(email).await.unwrap().is_none());

        payload["consent"] = consent();
        let (status, _, body) = send(&app, post_json(route, &payload, None)).await;
        assert_eq!(status, StatusCode::OK);
        let result: Value = serde_json::from_slice(&body).unwrap();
        let token = result["access_token"].as_str().unwrap();
        let token = if route.contains("sessions") {
            let user = st.repo.account_by_email(email).await.unwrap().unwrap();
            let memberships = st.repo.memberships(&user.id).await.unwrap();
            let (status, _, body) = send(
                &app,
                post_json("/v1/auth/sessions/workspace", &json!({"tenant_id":memberships[0].tenant_id}), Some(token)),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            serde_json::from_slice::<Value>(&body).unwrap()["access_token"].as_str().unwrap().to_owned()
        } else {
            token.to_owned()
        };
        assert_new_privacy(read_privacy(&app, &token).await);
    }
    let stale = signup_body("stale-worker@example.com");
    let (status, _, body) = send(&old_app, post_json("/v1/auth/register", &stale, None)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "registration_policy_required");
    assert!(st.repo.account_by_email("stale-worker@example.com").await.unwrap().is_none());

    let (status, headers, html) = send(&app, get("/signup")).await;
    assert_eq!(status, StatusCode::OK);
    let html = std::str::from_utf8(&html).unwrap();
    let (status, headers, result) =
        send(&app, web_signup("/signup?lang=en", Some(cookie_pair(&headers)), field(html, "csrf"), &[])).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(headers.get(header::SET_COOKIE).is_none());
    let result = std::str::from_utf8(&result).unwrap();
    assert!(result.contains("Account created"));
    assert!(result.contains("memoswish-app/releases"));
    assert!(!result.contains("synthetic-password"));
    assert!(!result.contains("browser@example.com"));
    let (status, _, body) = send(&app, post_json("/v1/auth/login", &signup_body("browser@example.com"), None)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_new_privacy(read_privacy(&app, body["access_token"].as_str().unwrap()).await);
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_sqlite_records_hosted_consent_and_preserves_legacy_clients() {
    hosted_signup_contracts(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_signup_records_hosted_consent_and_preserves_legacy_clients() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let (fixture, url) = crate::feature_tests::postgres_database(&owner).await;
        hosted_signup_contracts(Some(url)).await;
        fixture.cleanup().await;
    });
}

async fn signup_page_validation(database_url: Option<String>) {
    let browser_url = url::Url::parse("https://example.com/team/learn/signup").unwrap();
    let mut policy = memoswish_protocol::examples::sample_privacy_policy();
    policy.privacy_url.clear();
    policy.terms_url.clear();
    policy.allowed_regions.push("Region <script> \" &".into());
    let st = state(Config {
        database_url: database_url.or_else(|| Some("sqlite::memory:".into())),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        privacy: policy,
        legal: crate::privacy_tests::sample_community_legal_config("https://example.com/team/learn"),
        admission: crate::AdmissionConfig { password_source_burst: 60, ..Default::default() },
        ..Default::default()
    })
    .await;
    // 反代剥离安装前缀后，浏览器解析的相对路径仍指向同一安装。
    let app = crate::auth_defenses::test_router(st.clone());
    let get_signup = Request::get("/signup?lang=zh&oauth=https%3A%2F%2Fexample.com")
        .header(header::ACCEPT_LANGUAGE, "en")
        .body(Body::empty())
        .unwrap();
    let (status, headers, html) = send(&app, get_signup).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(headers[header::CONTENT_SECURITY_POLICY], crate::web::CSP);
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let set_cookie = headers[header::SET_COOKIE].to_str().unwrap();
    for flag in ["__Host-lt-signup=", "Path=/", "Secure", "HttpOnly", "SameSite=Strict", "Max-Age=3600"] {
        assert!(set_cookie.contains(flag));
    }
    let html = std::str::from_utf8(&html).unwrap();
    assert!(html.contains(r#"<html lang="zh-CN">"#));
    assert!(html.contains(r#"action="signup?lang=zh""#));
    assert!(html.contains(r#"href="legal/privacy""#));
    assert!(html.contains(r#"href="legal/terms""#));
    assert_eq!(browser_url.join("signup?lang=zh").unwrap().path(), "/team/learn/signup");
    assert_eq!(browser_url.join("legal/privacy").unwrap().path(), "/team/learn/legal/privacy");
    assert!(html.contains("Region &lt;script&gt; &quot; &amp;"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("https://example.com"));
    for id in ["signup-email", "signup-password", "signup-confirm", "signup-display", "adult-region"] {
        assert!(html.contains(&format!("for=\"{id}\"")));
        assert!(html.contains(&format!("id=\"{id}\"")));
    }
    assert!(html.contains("<style>") && html.contains("至少 8 个字符"));
    let get_en =
        Request::get("/signup").header(header::ACCEPT_LANGUAGE, "zh;q=.3,en-GB;q=.9").body(Body::empty()).unwrap();
    assert!(std::str::from_utf8(&send(&app, get_en).await.2).unwrap().contains(r#"<html lang="en">"#));

    let path = "/signup?lang=en";
    let cookie = cookie_pair(&headers);
    let csrf = field(html, "csrf");
    for (cookie, csrf) in [(None, csrf), (Some(cookie), "other")] {
        let (status, _, html) = send(&app, web_signup(path, cookie, csrf, &[])).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(std::str::from_utf8(&html).unwrap().contains("role=\"alert\""));
    }
    let changes = [
        ("website", "bot-input"),
        ("agree", ""),
        ("adult", ""),
        ("adult_region", "unsupported"),
        ("confirm_password", "wrong"),
        ("display_name", " "),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let email = format!("invalid-{index}@example.com");
        let (status, renewed, html) =
            send(&app, web_signup(path, Some(cookie), csrf, &[change, ("email", &email)])).await;
        assert!(st.repo.account_by_email(&email).await.unwrap().is_none());
        assert_eq!(status, StatusCode::BAD_REQUEST, "{change:?}");
        // 重填表单续期同一令牌，不会因为首次打开页面时的期限而失效。
        assert_eq!(cookie_pair(&renewed), cookie);
        assert!(renewed[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=3600"));
        let html = std::str::from_utf8(&html).unwrap();
        assert!(html.contains("role=\"alert\""));
        assert!(!html.contains("bot-input"));
        // 已填写的邮箱保留，密码必须重新输入。
        assert!(html.contains(&format!("name=\"email\" value=\"{email}\"")));
        assert!(!html.contains("synthetic-password"));
    }
    for changes in [
        [("email", "invalid-email"), ("display_name", "Learner")],
        [("email", "invalid-name@example.com"), ("display_name", " ")],
        [("password", "short"), ("confirm_password", "short")],
    ] {
        let mut body = signup_body("browser@example.com");
        body["consent"] = consent();
        for (field, value) in changes {
            if field != "confirm_password" {
                body[field] = json!(value);
            }
        }
        let api = send(&app, post_json("/v1/auth/register", &body, None)).await.0;
        let web = send(&app, web_signup(path, Some(cookie), csrf, &changes)).await.0;
        assert_eq!(api, StatusCode::BAD_REQUEST);
        assert_eq!(web, api);
    }
    let (status, _, body) = send(&app, web_signup(path, Some(cookie), csrf, &[("terms_version", "stale")])).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("The policy was updated."));
    assert_eq!(field(html, "terms_version"), "terms-v1");
    assert!(!html.contains(" checked"));
    assert!(st.repo.account_by_email("browser@example.com").await.unwrap().is_none());

    // 使用不同标识验证注册成功及重复提交，避免用尽此前负例的账户预算。
    let email = [("email", "duplicate@example.com")];
    assert_eq!(send(&app, web_signup(path, Some(cookie), csrf, &email)).await.0, StatusCode::CREATED);
    let (status, _, body) = send(&app, web_signup(path, Some(cookie), csrf, &email)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(std::str::from_utf8(&body).unwrap().contains("already in use"));
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

fn unread_signup(path: &str) -> Request<Body> {
    let body = Body::from_stream(futures::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<axum::body::Bytes, std::io::Error>>> {
            panic!("Signup guard polled a body it should reject unread");
        },
    ));
    Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(body).unwrap()
}

async fn signup_page_gate(database_url: Option<String>) {
    for open in [false, true] {
        let st = state(Config {
            database_url: database_url.clone().or_else(|| Some("sqlite::memory:".into())),
            mode: DeploymentMode::MultiTenant,
            registration_open: open,
            admission: crate::AdmissionConfig {
                password_source_burst: 3,
                password_source_refill_secs: 30,
                ..Default::default()
            },
            ..Default::default()
        })
        .await;
        let app = crate::auth_defenses::test_router(st.clone());
        let (status, headers, body) = send(&app, get("/signup?lang=en")).await;
        let html = std::str::from_utf8(&body).unwrap();
        if open {
            assert_eq!(status, StatusCode::OK);
            let prefix = "email=browser%40example.com&padding=";
            let at_limit = format!("{prefix}{}", "x".repeat(16 * 1024 - prefix.len()));
            for (body, expected, message) in [
                (at_limit.clone(), StatusCode::FORBIDDEN, "The sign-up form expired"),
                (at_limit + "x", StatusCode::BAD_REQUEST, "Check your form and try again"),
            ] {
                let req = Request::post("/signup?lang=en")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap();
                let (status, _, html) = send(&app, req).await;
                assert_eq!(status, expected);
                assert!(std::str::from_utf8(&html).unwrap().contains(message));
            }

            let req = post_json("/v1/auth/register", &signup_body("api@example.com"), None);
            assert_eq!(send(&app, req).await.0, StatusCode::OK);
            let (status, headers, html) = send(&app, unread_signup("/signup?lang=en")).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(headers[header::RETRY_AFTER], "30");
            assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
            assert!(std::str::from_utf8(&html).unwrap().contains("Too many requests"));
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(!headers.contains_key(header::SET_COOKIE));
            assert!(html.contains("Registration is closed"));
            assert!(!html.contains("<form"));
            for (path, message) in [("/signup?lang=en", "Registration is closed"), ("/signup", "注册暂未开放")] {
                let (status, headers, html) = send(&app, unread_signup(path)).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(headers[header::CACHE_CONTROL], "no-store");
                assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
                assert!(headers.get_all(header::VARY).iter().any(|value| value == "Accept-Language"));
                assert!(std::str::from_utf8(&html).unwrap().contains(message));
            }
        }
        assert!(st.repo.account_by_email("browser@example.com").await.unwrap().is_none());
        crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
    }
}

#[tokio::test]
async fn signup_page_protects_form_and_shares_json_validation() {
    signup_page_validation(None).await;
}

#[tokio::test]
async fn signup_page_closed_and_source_limits_apply_before_registration() {
    signup_page_gate(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_signup_page_validates_and_enforces_gate_and_limits() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let (fixture, url) = crate::feature_tests::postgres_database(&owner).await;
        signup_page_validation(Some(url)).await;
        fixture.cleanup().await;
        let (fixture, url) = crate::feature_tests::postgres_database(&owner).await;
        signup_page_gate(Some(url)).await;
        fixture.cleanup().await;
    });
}

#[tokio::test]
async fn session_refresh_budget_is_charged_per_client_source() {
    let st = state(Config { mode: DeploymentMode::MultiTenant, registration_open: true, ..Default::default() }).await;
    let router = crate::api::router(st.clone());
    let with_peer = |peer: &str| router.clone().layer(Extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap())));
    let noisy = with_peer("192.0.2.30:1000");
    let other = with_peer("192.0.2.31:1000");
    let refresh =
        || post_json("/v1/auth/sessions/refresh", &json!({"refresh_token":"synthetic-invalid-refresh"}), None);
    // 默认桶允许 60 次；同一来源超额后被拒，其他来源仍按凭据结果处理。
    let mut limited = false;
    for _ in 0..80 {
        if send(&noisy, refresh()).await.0 == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
    }
    assert!(limited, "one source must still be rate limited");
    let (status, _, _) = send(&other, refresh()).await;
    assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "another client keeps its own refresh budget");
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn signup_with_one_region_states_it_in_the_declaration() {
    let mut policy = memoswish_protocol::examples::sample_privacy_policy();
    policy.allowed_regions = vec!["example-region".into()];
    let st = state(Config {
        database_url: Some("sqlite::memory:".into()),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        privacy: policy,
        ..Default::default()
    })
    .await;
    let app = crate::auth_defenses::test_router(st.clone());
    let (status, headers, html) = send(&app, get("/signup?lang=en")).await;
    assert_eq!(status, StatusCode::OK);
    let html = std::str::from_utf8(&html).unwrap();
    // 只开放一个地区时不需要选择，但声明里写明并照常提交。
    assert!(!html.contains("<select"));
    assert_eq!(field(html, "adult_region"), "example-region");
    assert!(html.contains("age of majority there: example-region"));
    let request = web_signup("/signup?lang=en", Some(cookie_pair(&headers)), field(html, "csrf"), &[]);
    assert_eq!(send(&app, request).await.0, StatusCode::CREATED);
    crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
}

#[tokio::test]
async fn server_home_page_says_what_to_do_next() {
    for open in [true, false] {
        let st = state(Config {
            database_url: Some("sqlite::memory:".into()),
            mode: DeploymentMode::MultiTenant,
            registration_open: open,
            ..Default::default()
        })
        .await;
        let app = crate::auth_defenses::test_router(st.clone());
        let (status, headers, html) = send(&app, get("/?lang=en")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_SECURITY_POLICY], crate::web::CSP);
        let html = std::str::from_utf8(&html).unwrap();
        assert!(html.contains("This is a Memoswish server") && html.contains("memoswish-app/releases"));
        assert_eq!(html.contains("href=\"signup\""), open);
        crate::runtime::cleanup_test_app(&st.config.data_dir, &[&st]).await;
    }
}
