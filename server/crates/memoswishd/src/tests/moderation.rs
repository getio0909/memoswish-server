//! 双库通过 HTTP 和混排读取钩子核对个人过滤、旧游标重放与运营下架。
use super::*;
use memoswish_core::community::{CatalogViewer, ModerationAction};
use memoswish_protocol::RegisterRequest;

const DECK: &str = "starter-grid-walk";
const AUTHOR: &str = "starter-press";

async fn call(app: &Router, method: &str, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let (status, _, bytes) = send(app, req.body(Body::from(body.to_string())).unwrap()).await;
    (status, bytes)
}

struct Reader<'a> {
    app: &'a Router,
    state: &'a AppState,
    token: &'a str,
    user: &'a str,
    cursor: String,
    anonymous_cursor: String,
}

impl Reader<'_> {
    async fn visible(&self, personal: bool, public: bool) {
        let status = |visible| if visible { StatusCode::OK } else { StatusCode::NOT_FOUND };
        for (path, token, expected) in [
            (format!("/v1/community/decks/{DECK}"), Some(self.token), personal),
            (format!("/c/{DECK}"), Some(self.token), personal),
            (format!("/c/{DECK}"), None, public),
        ] {
            assert_eq!(call(self.app, "GET", &path, token, Value::Null).await.0, status(expected), "{path}");
        }
        for (path, token, expected) in [
            ("/v1/community/decks".to_owned(), Some(self.token), personal),
            ("/v1/community/subscriptions".to_owned(), Some(self.token), personal),
            ("/v1/community/feed".to_owned(), None, public),
            (format!("/v1/community/feed?cursor={}", self.anonymous_cursor), None, public),
        ] {
            let (code, bytes) = call(self.app, "GET", &path, token, Value::Null).await;
            assert_eq!(code, StatusCode::OK, "{path}");
            let page: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["public_deck_id"] == DECK || v["deck"]["public_deck_id"] == DECK),
                expected,
                "{path}"
            );
        }
        for cursor in [None, Some(self.cursor.as_str())] {
            let mixed = self
                .state
                .repo
                .previews(CatalogViewer::Account { user_id: self.user }, cursor, 10, None)
                .await
                .unwrap();
            assert_eq!(mixed.items.iter().any(|p| p.public_deck_id == DECK), personal);
        }
        let cmd = json!({"public_deck_id":DECK,"public_version":1});
        assert_eq!(call(self.app, "POST", "/v1/community/forks", Some(self.token), cmd).await.0, status(personal));
    }

    async fn command(&self, method: &str, path: &str, body: Value) {
        assert_eq!(call(self.app, method, path, Some(self.token), body).await.0, StatusCode::NO_CONTENT, "{path}");
    }
}

async fn suite(database_url: String) {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let state = AppState::assemble(Config {
        data_dir: dir.clone(),
        database_url: Some(database_url),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        mcp: crate::config::McpConfig { rate_limit_burst: 8, rate_limit_per_sec: 0.01, ..Default::default() },
        community: crate::community::CommunityConfig { enabled: true, ..Default::default() },
        ..Default::default()
    })
    .await
    .unwrap();
    state.repo.seed_community().await.unwrap();
    let root = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "reader@example.com".into(),
            display_name: "Reader".into(),
            password: "reader phrase 123".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let tenant = state.services.auth.session_memberships(&root.access_token).await.unwrap()[0].tenant_id.clone();
    let ws = state.services.auth.select_session_workspace(&root.access_token, &tenant).await.unwrap();
    let operator = memoswish_application::moderation::operator(
        state.repo.as_ref(),
        &root.access_token,
        std::slice::from_ref(&root.account.user_id),
    )
    .await
    .unwrap();
    let app = crate::auth_defenses::test_router(state.clone());
    let viewer = CatalogViewer::Account { user_id: &root.account.user_id };
    let reader = Reader {
        app: &app,
        state: &state,
        token: &ws.access_token,
        user: &root.account.user_id,
        cursor: state.repo.previews(viewer, None, 1, None).await.unwrap().next_cursor.unwrap(),
        anonymous_cursor: state
            .repo
            .previews(CatalogViewer::Anonymous, None, 1, None)
            .await
            .unwrap()
            .next_cursor
            .unwrap(),
    };
    reader.command("PUT", "/v1/community/subscription", json!({"public_deck_id":DECK,"subscribed":true})).await;
    reader.visible(true, true).await;
    for (route, list, key, flag, id, page_key) in [
        ("hidden-deck", "hidden-decks", "public_deck_id", "hidden", DECK, "public_deck_ids"),
        ("blocked-author", "blocked-authors", "public_author_id", "blocked", AUTHOR, "public_author_ids"),
    ] {
        let path = format!("/v1/community/{route}");
        reader.command("PUT", &path, json!({key:id,flag:true})).await;
        reader.visible(false, true).await;
        let (_, bytes) = call(&app, "GET", &format!("/v1/community/{list}"), Some(reader.token), Value::Null).await;
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()[page_key], json!([id]));
        reader.command("PUT", &path, json!({key:id,flag:false})).await;
        reader.visible(true, true).await;
    }
    assert_eq!(
        call(&app, "GET", &format!("/c/{DECK}"), Some("invalid"), Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    for (text, status) in [("字".repeat(500), StatusCode::NO_CONTENT), ("字".repeat(501), StatusCode::BAD_REQUEST)] {
        assert_eq!(
            call(
                &app,
                "POST",
                "/v1/community/reports",
                Some(reader.token),
                json!({"public_deck_id":DECK,"public_version":1,"reason":text})
            )
            .await
            .0,
            status
        );
    }
    state
        .repo
        .moderate(&operator, &ModerationAction::TakeDown { public_deck_id: DECK.into(), expected_version: 1 }, "review")
        .await
        .unwrap();
    reader.visible(false, false).await;
    state
        .repo
        .moderate(
            &operator,
            &ModerationAction::Restore { public_deck_id: DECK.into(), expected_version: 1 },
            "restored",
        )
        .await
        .unwrap();
    reader.visible(true, true).await;
    let path = "/v1/community/reports";
    let card = json!({"public_deck_id":DECK,"public_version":1,"card_id":"card-1",
        "reason":"incorrect_content","note":"字".repeat(500)});
    assert_eq!(call(&app, "POST", path, None, card.clone()).await.0, StatusCode::UNAUTHORIZED);
    for (change, status) in [
        (json!({"card_id":"card-0"}), StatusCode::BAD_REQUEST),
        (json!({"card_id":"card-999"}), StatusCode::NOT_FOUND),
        (json!({"reason":"spam: disguised"}), StatusCode::BAD_REQUEST),
        (json!({"note":"字".repeat(501)}), StatusCode::BAD_REQUEST),
        (json!({}), StatusCode::NO_CONTENT),
        (json!({"reason":"unclear","note":"different retry"}), StatusCode::NO_CONTENT),
    ] {
        let mut cmd = card.clone();
        cmd.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        assert_eq!(call(&app, "POST", path, Some(reader.token), cmd).await.0, status);
    }
    assert_eq!(call(&app, "POST", path, Some(reader.token), card).await.0, StatusCode::TOO_MANY_REQUESTS);
    let owner_path = "/v1/community/owner/card-reports";
    assert_eq!(call(&app, "GET", owner_path, None, Value::Null).await.0, StatusCode::UNAUTHORIZED);
    let (status, bytes) = call(&app, "GET", owner_path, Some(reader.token), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), json!({"groups":[]}));
    let reports = state.repo.reports(&operator, None, 20).await.unwrap();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().any(|report| report.report.card_id.as_deref() == Some("card-1")
        && report.category == "incorrect_content"
        && report.report.note.as_ref().unwrap().chars().count() == 500));
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

#[tokio::test]
async fn sqlite_community_moderation_surfaces() {
    suite("sqlite::memory:".into()).await;
}

#[tokio::test]
async fn server_info_advertises_card_reports_only_with_the_community_route() {
    for (enabled, expected_status) in [(false, StatusCode::NOT_FOUND), (true, StatusCode::UNAUTHORIZED)] {
        let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
        let state = AppState::assemble(Config {
            data_dir: dir.clone(),
            database_url: Some("sqlite::memory:".into()),
            community: crate::community::CommunityConfig { enabled, ..Default::default() },
            ..Default::default()
        })
        .await
        .unwrap();
        let app = crate::auth_defenses::test_router(state.clone());
        let (status, info) = call(&app, "GET", "/v1/server-info", None, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&info).unwrap()["community_card_reports"], enabled);
        let report = json!({"public_deck_id": DECK, "public_version": 1, "card_id": "card-1", "reason": "unclear"});
        assert_eq!(call(&app, "POST", "/v1/community/reports", None, report).await.0, expected_status);
        drop(app);
        crate::runtime::cleanup_test_app(dir, &[&state]).await;
    }
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_moderation_surfaces() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        suite(fixture.database_url()).await;
        fixture.cleanup().await;
    });
}
