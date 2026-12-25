//! 同一组 HTTP 请求覆盖双库的协商、回执重放及治理投影。
use super::*;
use memoswish_protocol::{RegisterRequest, SessionResponse, examples};

async fn call(app: &Router, token: &str, method: &str, path: &str, language: &str, body: Value) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path).header(header::AUTHORIZATION, format!("Bearer {token}"));
    if !language.is_empty() {
        req = req.header(header::ACCEPT_LANGUAGE, language);
    }
    let req = req.header(header::CONTENT_TYPE, "application/json").body(Body::from(body.to_string())).unwrap();
    let (status, _, bytes) = send(app, req).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn page(app: &Router, token: &str, path: &str, language: &str) -> Value {
    let (status, body) = call(app, token, "GET", path, language, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

async fn mark_overdue(state: &AppState, tenant: &str, user: &str, card: &Card, now: chrono::DateTime<chrono::Utc>) {
    state
        .repo
        .upsert_memory(&memoswish_core::repo::MemoryState {
            tenant_id: tenant.into(),
            user_id: user.into(),
            card_id: card.id.clone(),
            stability: 1.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(now - chrono::Duration::days(3)),
            due: Some(now - chrono::Duration::days(1)),
            starred: false,
            last_rating: Some(3),
        })
        .await
        .unwrap();
}

async fn scheduling(app: &Router, state: &AppState, session: &SessionResponse, account: &str) {
    let workspace = session.workspace.as_ref().unwrap();
    let token = &session.access_token;
    let path = "/v1/feed?include_community=true&limit=1";
    let preview = page(app, token, path, "en").await;
    assert_eq!(preview["items"][0]["item_kind"], "community_preview");

    let template = examples::sample_card();
    // 单项页的默认到期池只保留 37 张，同一创建时间使末张稳定落在池外。
    let cards: Vec<_> =
        (0..38).map(|i| memoswish_protocol::Card { id: format!("review-{i:02}"), ..template.clone() }).collect();
    state.repo.insert_deck_with_cards(&workspace.tenant_id, &examples::sample_deck(), &cards).await.unwrap();
    let now = chrono::Utc::now();
    let last = cards.last().unwrap();
    mark_overdue(state, &workspace.tenant_id, &workspace.user_id, last, now).await;
    for (own_only, language) in [(true, "en"), (false, "fr")] {
        let (status, _) =
            call(app, account, "PATCH", "/v1/me/feed-preferences", "", json!({"only_own_knowledge":own_only})).await;
        assert_eq!(status, StatusCode::OK);
        let result = page(app, token, "/v1/feed?include_community=true&limit=2", language).await;
        let items = result["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["card"]["id"], last.id, "own_only={own_only}, language={language}");
        assert_ne!(items[1]["card"]["id"], last.id);
        assert_eq!(items[1]["item_kind"], "learning");
    }

    for card in &cards[..cards.len() - 1] {
        mark_overdue(state, &workspace.tenant_id, &workspace.user_id, card, now).await;
    }
    let mut unseen: std::collections::HashSet<_> = cards.iter().map(|c| c.id.as_str()).collect();
    let mut next = path.to_owned();
    for _ in &cards {
        let result = page(app, token, &next, "en").await;
        let items = result["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["item_kind"], "learning");
        let id = items[0]["card"]["id"].as_str().unwrap();
        assert!(unseen.remove(id), "repeated {id} with {unseen:?} still due");
        next = format!(
            "{path}&session_id={}&cursor={}",
            result["session_id"].as_str().unwrap(),
            result["next_cursor"].as_str().unwrap()
        );
    }
    assert!(unseen.is_empty());
}

/// 单独浏览社区时只有预览，本人的卡片、复习和当天的新卡数都不受影响。
async fn discover(app: &Router, state: &AppState) {
    let account = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "browser@example.com".into(),
            password: "a browsing phrase 123".into(),
            display_name: "Browser".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let tenant = &state.services.auth.session_memberships(&account.access_token).await.unwrap()[0].tenant_id;
    let session = state.services.auth.select_session_workspace(&account.access_token, tenant).await.unwrap();
    let token = &session.access_token;
    let deck = memoswish_protocol::Deck { id: "discover-own".into(), ..examples::sample_deck() };
    let card = Card { id: "discover-card".into(), deck_id: deck.id.clone(), ..examples::sample_card() };
    state.repo.insert_deck_with_cards(tenant, &deck, &[card]).await.unwrap();
    let before = page(app, token, "/v1/learning/preferences", "").await;
    let path = "/v1/feed?include_community=true&mode=discover&limit=2";
    let first = page(app, token, path, "en").await;
    assert_eq!(first["mode"], "discover");
    assert!(first["prefetch"]["entries"].as_array().unwrap().is_empty());
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["item_kind"] == "community_preview"));
    let next = format!(
        "{path}&session_id={}&cursor={}",
        first["session_id"].as_str().unwrap(),
        first["next_cursor"].as_str().unwrap()
    );
    let second = page(app, token, &next, "en").await;
    assert!(second["items"].as_array().unwrap().iter().all(|item| !items.contains(item)));
    assert_eq!(page(app, token, &next, "en").await, second);
    assert_eq!(page(app, token, "/v1/learning/preferences", "").await, before);
    let plain = next.replace("&mode=discover", "");
    assert_eq!(call(app, token, "GET", &plain, "en", Value::Null).await.0, StatusCode::CONFLICT);
    let own = page(app, token, "/v1/feed?mode=study&limit=2", "en").await;
    assert_eq!(own["items"].as_array().unwrap().len(), 1);
    assert_eq!(own["items"][0]["card"]["id"], "discover-card");
    let progress = json!({"due": 0, "new": 0, "practice": 0});
    assert_eq!(own["progress"], progress);
    let next = format!(
        "/v1/feed?mode=study&limit=2&session_id={}&cursor={}",
        own["session_id"].as_str().unwrap(),
        own["next_cursor"].as_str().unwrap()
    );
    let finished = page(app, token, &next, "en").await;
    assert_eq!((&finished["items"], &finished["progress"]), (&json!([]), &progress));
    for invalid in [
        "/v1/feed?mode=practice&include_community=true",
        "/v1/feed?mode=discover",
        "/v1/feed?mode=discover&include_community=true&deck_id=discover-own",
        "/v1/feed?mode=study&include_community=true",
    ] {
        assert_eq!(call(app, token, "GET", invalid, "en", Value::Null).await.0, StatusCode::BAD_REQUEST);
    }
    state.repo.delete_deck(tenant, &deck.id).await.unwrap();
}

// PUBLIC8 写路径在并行分支，此处直接驱动 PUBLIC7 的可见性投影。
async fn project(database: &str, sql: &str, user: &str) {
    if database.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(database).await.unwrap();
        sqlx::query(sql).bind(user).execute(&pool).await.unwrap();
        pool.close().await;
    } else {
        #[cfg(feature = "postgres")]
        {
            let pool = sqlx::PgPool::connect(database).await.unwrap();
            sqlx::query(sql).bind(user).execute(&pool).await.unwrap();
            pool.close().await;
        }
    }
}

async fn preferred_language(app: &Router, state: &AppState) {
    let account = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "locale-reader@example.com".into(),
            password: "example locale phrase 123".into(),
            display_name: "Locale reader".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let tenant = &state.services.auth.session_memberships(&account.access_token).await.unwrap()[0].tenant_id;
    let session = state.services.auth.select_session_workspace(&account.access_token, tenant).await.unwrap();
    let token = &session.access_token;
    let path = "/v1/feed?include_community=true&limit=1&request_id=language";
    let english = page(app, token, &format!("{path}&preferred_community_language=EN-GB"), "").await;
    assert_eq!(english["items"][0]["public_deck_id"], "starter-paper-folds");
    assert_eq!(english["items"][0]["card_index"], 0);
    assert_eq!(page(app, token, &format!("{path}&preferred_community_language=zh-Hans"), "").await, english);
    let fallback =
        page(app, token, "/v1/feed?include_community=true&limit=1&preferred_community_language=fr", "").await;
    assert_eq!(fallback["items"][0]["public_deck_id"], "starter-grid-walk");

    let (status, body) = call(
        app,
        token,
        "PUT",
        "/v1/community/subscription",
        "",
        json!({"public_deck_id":"starter-paper-folds","subscribed":true}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let follow =
        page(app, token, "/v1/feed?include_community=true&limit=1&preferred_community_language=zh", "zh").await;
    assert_eq!(follow["items"][0]["public_deck_id"], "starter-paper-folds");
    assert_eq!(follow["items"][0]["card_index"], 1);

    let (status, copy) = call(
        app,
        token,
        "POST",
        "/v1/community/forks",
        "",
        json!({"public_deck_id":"starter-paper-folds","public_version":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    let joined = page(app, token, "/v1/feed?include_community=true&limit=1&preferred_community_language=zh", "").await;
    assert_eq!(joined["items"][0]["item_kind"], "learning");
    assert_eq!(joined["items"][0]["card"]["deck_id"], copy["deck_id"]);

    let catalog = page(app, token, "/v1/community/decks?language=en", "").await;
    let listed = catalog["items"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["public_deck_id"], "starter-paper-folds");
}

async fn scenario(database_url: Option<String>) {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let cfg = Config {
        database_url,
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        community: crate::community::CommunityConfig { enabled: true, seed_starters: true, ..Default::default() },
        ..Default::default()
    };
    let db = cfg.database_url();
    let state = AppState::build(cfg).await.unwrap();
    let account = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "learner@example.com".into(),
            password: "a sample phrase 123".into(),
            display_name: "Reader".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let tenant = state.services.auth.session_memberships(&account.access_token).await.unwrap()[0].tenant_id.clone();
    let session = state.services.auth.select_session_workspace(&account.access_token, &tenant).await.unwrap();
    let token = &session.access_token;
    let app = crate::auth_defenses::test_router(state.clone());
    preferred_language(&app, &state).await;
    let preference = "/v1/me/feed-preferences";
    assert_eq!(page(&app, &account.access_token, preference, "").await["only_own_knowledge"], false);
    let empty = "/v1/feed?request_id=empty&include_community=true&limit=1";
    let other = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "second@example.com".into(),
            password: "a sample phrase 234".into(),
            display_name: "Second reader".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let other_tenant = state.services.auth.session_memberships(&other.access_token).await.unwrap()[0].tenant_id.clone();
    let other_session = state.services.auth.select_session_workspace(&other.access_token, &other_tenant).await.unwrap();
    let start = "/v1/feed?include_community=true&limit=1";
    for excluded in ["en;q=0", "*;q=0"] {
        assert_eq!(page(&app, &other_session.access_token, start, excluded).await["items"], json!([]));
    }
    let wildcard = page(&app, &other_session.access_token, start, "*, EN-US;Q=0").await;
    assert_eq!(wildcard["items"][0]["public_deck_id"], "starter-grid-walk");
    let guest_start = page(&app, &other_session.access_token, "/v1/feed?include_community=true&limit=3", "").await;
    assert_eq!(guest_start["items"].as_array().unwrap().len(), 3);
    assert!(guest_start["items"].as_array().unwrap().iter().all(|i| i["item_kind"] == "community_preview"));
    let (first, retried) = tokio::join!(page(&app, token, empty, "en-US"), page(&app, token, empty, "en-US"));
    assert_eq!(first, retried);
    let preview = &first["items"][0];
    assert_eq!(preview["item_kind"], "community_preview");
    assert_eq!(preview["public_deck_id"], "starter-paper-folds");
    assert_eq!(preview.get("delivery_id"), Some(&Value::Null));
    assert_eq!(preview["card_index"], 0);
    assert!(first["prefetch"]["entries"].as_array().unwrap().is_empty());
    let next = format!(
        "/v1/feed?include_community=true&limit=1&session_id={}&cursor={}",
        first["session_id"].as_str().unwrap(),
        first["next_cursor"].as_str().unwrap()
    );
    assert!(!call(&app, &other_session.access_token, "GET", &next, "", Value::Null).await.0.is_success());
    let second = page(&app, token, &next, "en").await;
    assert_eq!(second["items"][0]["card_index"], 1);
    assert_eq!(page(&app, token, &next, "en").await, second);
    assert_eq!(page(&app, token, empty, "en").await, first);
    assert!(
        page(&app, token, "/v1/feed?include_community=true&limit=1", "en").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        call(&app, token, "GET", &next.replace("include_community=true", "include_community=false"), "en", Value::Null)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, _) =
        call(&app, &account.access_token, "PATCH", preference, "", json!({"only_own_knowledge":true})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page(&app, token, empty, "en").await["items"], json!([]));
    assert_eq!(call(&app, token, "GET", "/v1/community/feed", "", Value::Null).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(page(&app, token, "/v1/feed?include_community=true", "").await["items"], json!([]));
    assert_eq!(
        call(&app, &account.access_token, "PATCH", preference, "", json!({"only_own_knowledge":false})).await.0,
        StatusCode::OK
    );
    assert_eq!(page(&app, token, empty, "en").await, first);

    let deck = examples::sample_deck();
    let cards: Vec<_> =
        (0..6).map(|i| memoswish_protocol::Card { id: format!("study-{i}"), ..examples::sample_card() }).collect();
    state.repo.insert_deck_with_cards(&tenant, &deck, &cards).await.unwrap();
    let legacy = "/v1/feed?request_id=legacy&limit=5";
    let old = page(&app, token, legacy, "").await;
    assert_eq!(page(&app, token, &format!("{legacy}&include_community=false"), "").await, old);
    assert!(old["items"].as_array().unwrap().iter().all(|i| i.get("item_kind").is_none()));
    assert_eq!(
        call(&app, token, "GET", &format!("{legacy}&include_community=true"), "", Value::Null).await.0,
        StatusCode::CONFLICT
    );
    let scoped = page(&app, token, &format!("/v1/feed?include_community=true&deck_id={}", deck.id), "").await;
    assert!(scoped["items"].as_array().unwrap().iter().all(|i| i["item_kind"] == "learning"));
    discover(&app, &state).await;
    let mixed = "/v1/feed?include_community=true&limit=5&request_id=mixed";
    let both = page(&app, token, mixed, "zh").await;
    let items = both["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert!(items[..4].iter().all(|i| i["item_kind"] == "learning"));
    assert_eq!(items[4]["item_kind"], "community_preview");
    assert_eq!(both["prefetch"]["entries"].as_array().unwrap().len(), 4);
    assert_eq!(page(&app, token, mixed, "zh").await, both);
    // 单项分页延续上页比例。
    let mut short = page(&app, token, "/v1/feed?include_community=true&limit=1", "zh").await;
    for _ in 0..4 {
        assert_eq!(short["items"][0]["item_kind"], "learning");
        let path = format!(
            "/v1/feed?include_community=true&limit=1&session_id={}&cursor={}",
            short["session_id"].as_str().unwrap(),
            short["next_cursor"].as_str().unwrap()
        );
        short = page(&app, token, &path, "zh").await;
    }
    assert_eq!(short["items"][0]["item_kind"], "community_preview");
    let mut batch = serde_json::to_value(examples::sample_feedback_batch()).unwrap();
    batch["session_id"] = both["session_id"].clone();
    let mut event = batch["events"][0].clone();
    event["slot"] = items[0]["slot"].clone();
    event["card_id"] = items[0]["card"]["id"].clone();
    event["delivery_id"] = items[0]["delivery_id"].clone();
    let mut forged = event.clone();
    forged["event_id"] = json!("tagged-preview");
    forged["item_kind"] = items[4]["item_kind"].clone();
    let mut public = event.clone();
    public["event_id"] = json!("public-deck");
    public["card_id"] = items[4]["public_deck_id"].clone();
    let mut missing = event.clone();
    missing["event_id"] = json!("unattributed");
    missing["delivery_id"] = Value::Null;
    batch["events"] = json!([forged, public, missing, event]);
    let (status, ack) = call(&app, token, "POST", "/v1/feedback", "", batch).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["accepted"], 1, "{ack}");
    assert_eq!(ack["rejected"].as_array().unwrap().len(), 3);
    let user = &account.account.user_id;
    project(&db, "INSERT INTO community_hidden_decks(user_id,public_deck_id) VALUES($1,'starter-grid-walk')", user)
        .await;
    assert_eq!(page(&app, token, mixed, "zh").await["items"], json!(&items[..4]));
    project(&db, "DELETE FROM community_hidden_decks WHERE user_id=$1", user).await;
    project(&db, "INSERT INTO community_blocked_authors(user_id,public_author_id) VALUES($1,'starter-press')", user)
        .await;
    assert_eq!(page(&app, token, empty, "en").await["items"], json!([]));
    project(&db, "DELETE FROM community_blocked_authors WHERE user_id=$1", user).await;
    project(&db, "INSERT INTO community_additions(public_deck_id,user_id) VALUES('starter-paper-folds',$1)", user)
        .await;
    assert_eq!(page(&app, token, empty, "en").await["items"], json!([]));
    project(&db,"INSERT INTO community_subscriptions(user_id,public_deck_id,baseline_version) VALUES($1,'starter-paper-folds',1)",user).await;
    project(&db,"INSERT INTO community_versions(public_deck_id,public_version,snapshot_json,published_at_ms) SELECT public_deck_id,2,snapshot_json,published_at_ms FROM community_versions WHERE public_deck_id=$1","starter-paper-folds").await;
    project(&db, "UPDATE community_catalog SET current_version=2 WHERE public_deck_id=$1", "starter-paper-folds").await;
    let followed = "/v1/feed?include_community=true&limit=5&request_id=followed&preferred_community_language=zh";
    let updated = page(&app, token, followed, "zh").await;
    let new_version =
        updated["items"].as_array().unwrap().iter().find(|i| i["item_kind"] == "community_preview").unwrap();
    assert_eq!(new_version["public_deck_id"], "starter-paper-folds");
    assert_eq!(new_version["public_version"], 2);
    // 当前版本下架后，访客分页、新混排和已签发页面的重放均须重新检查可见性。
    let deck_id = "starter-paper-folds";
    project(&db, "UPDATE community_versions SET taken_down=1 WHERE public_deck_id=$1 AND public_version=2", deck_id)
        .await;
    let (status, _, body) = send(&app, get("/v1/community/feed")).await;
    assert_eq!(status, StatusCode::OK);
    let guest: Value = serde_json::from_slice(&body).unwrap();
    assert!(guest["items"].as_array().unwrap().iter().all(|item| item["public_deck_id"] != deck_id));
    for path in [followed, "/v1/feed?include_community=true&limit=5&request_id=after-takedown"] {
        assert!(
            page(&app, token, path, "zh").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["public_deck_id"] != deck_id)
        );
    }
    project(&db, "UPDATE community_versions SET taken_down=0 WHERE public_deck_id=$1 AND public_version=2", deck_id)
        .await;
    project(&db, "UPDATE community_catalog SET taken_down=1 WHERE public_deck_id=$1", "starter-paper-folds").await;
    assert!(
        page(&app, token, followed, "zh").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["item_kind"] == "learning")
    );
    let now = chrono::Utc::now();
    for card in &cards {
        mark_overdue(&state, &tenant, user, card, now).await;
    }
    project(&db, "UPDATE community_catalog SET taken_down=0 WHERE public_deck_id=$1", "starter-paper-folds").await;
    let due = page(&app, token, "/v1/feed?include_community=true&request_id=due&limit=5", "en").await;
    assert_eq!(due["items"].as_array().unwrap().len(), 5);
    assert!(due["items"].as_array().unwrap().iter().all(|i| i["item_kind"] == "learning" && i["reason"] == "due"));
    scheduling(&app, &state, &other_session, &other.access_token).await;
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn community_mixed_feed_sqlite() {
    scenario(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL"]
fn community_mixed_feed_postgres() {
    memoswish_storage::pg_test_support::run_pg_test(|test| async move {
        let url = crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap();
        let fixture = test.fixture(&url).await;
        scenario(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}
