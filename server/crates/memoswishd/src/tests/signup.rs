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
