//! 真实 HTTP 验证控制错误包络、持久化、回执与学习统计边界。
use super::*;
async fn get(app: &Router, path: &str) -> (StatusCode, Value) {
    let (status, headers, body) = send(app, Request::get(path).body(Body::empty()).unwrap()).await;
    if path.starts_with("/v1/learning/") {
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    }
    (status, serde_json::from_slice(&body).unwrap())
}
async fn command(app: &Router, path: &str, input: Value, expected: StatusCode) -> Value {
    let (status, headers, body) = send(app, post_json(path, &input, None)).await;
    assert_eq!(status, expected, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    serde_json::from_slice(&body).unwrap()
}
#[tokio::test]
async fn p33_learning_controls_http_replay_restart_and_negative_commands() {
    let dir = std::env::temp_dir().join(format!("memoswish-p33-http-{}", memoswish_core::ids::new_id()));
    let cfg = Config { data_dir: dir.clone(), seed_demo: true, ..Config::default() };
    let state = AppState::build(cfg.clone()).await.unwrap();
    let app = crate::auth_defenses::test_router(state.clone());
    let prefs = get(&app, "/v1/learning/preferences").await.1;
    assert_eq!(prefs, json!({"revision":0,"effective_retention":0.9,"new_cards_today":0}));
    let malformed = "/v1/learning/cards/%FF/control";
    let (status, error) = get(&app, malformed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["code"], "bad_request");
    assert!(error["message"].is_string());
    let error = command(&app, malformed, json!({"expected_revision":0,"action":"bury"}), StatusCode::BAD_REQUEST).await;
    assert_eq!(error["code"], "bad_request");
    assert!(error["message"].is_string());
    for input in [
        json!({"expected_revision":0,"desired_retention":0.49}),
        json!({"expected_revision":0,"desired_retention":1.0}),
        json!({"expected_revision":0,"desired_retention":"NaN"}),
        json!({"desired_retention":0.8}),
        json!({"expected_revision":0,"desired_retention":0.8,"toggle":true}),
    ] {
        let error = command(&app, "/v1/learning/preferences", input, StatusCode::BAD_REQUEST).await;
        assert!(error.get("code").is_some());
    }
    let prefs = command(
        &app,
        "/v1/learning/preferences",
        json!({"expected_revision":0,"desired_retention":0.82}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(prefs["effective_retention"], 0.82);
    assert_eq!(command(&app, "/v1/learning/preferences", json!({"expected_revision":1}), StatusCode::OK).await, prefs);
    command(
        &app,
        "/v1/learning/preferences",
        json!({"expected_revision":0,"desired_retention":0.82}),
        StatusCode::CONFLICT,
    )
    .await;
    let issued = get(&app, "/v1/feed?request_id=p33-original&limit=10").await.1;
    let items = issued["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(items.len() <= 4);
    let id = items[0]["card"]["id"].as_str().unwrap();
    let path = format!("/v1/learning/cards/{id}/control");
    let before = get(&app, "/v1/stats").await.1;
    let control = command(&app, &path, json!({"expected_revision":0,"action":"bury"}), StatusCode::OK).await;
    assert!(control["buried_until"].is_string());
    command(&app, &path, json!({"expected_revision":0,"action":"bury"}), StatusCode::CONFLICT).await;
    assert_eq!(get(&app, &path).await.1, control);
    assert_eq!(get(&app, "/v1/stats").await.1, before);
    assert_eq!(get(&app, "/v1/feed?request_id=p33-original&limit=10").await.1, issued);
    assert_eq!(get(&app, "/v1/learning/hidden?limit=1").await.1["items"][0]["card_id"], id);
    assert_eq!(get(&app, "/v1/learning/cards/foreign-id/control").await.0, StatusCode::NOT_FOUND);
    command(
        &app,
        "/v1/learning/cards/foreign-id/control",
        json!({"expected_revision":0,"action":"suspend"}),
        StatusCode::NOT_FOUND,
    )
    .await;
    command(&app, &path, json!({"expected_revision":1,"action":"toggle"}), StatusCode::BAD_REQUEST).await;
    state.services.operations.close();
    state.services.operations.wait().await;
    drop(app);
    drop(state);
    let state = AppState::build(cfg).await.unwrap();
    let app = crate::auth_defenses::test_router(state.clone());
    assert_eq!(get(&app, &path).await.1, control);
    let restarted = get(&app, "/v1/learning/preferences").await.1;
    for field in ["revision", "desired_retention", "effective_retention"] {
        assert_eq!(restarted[field], prefs[field]);
    }
    let list = get(&app, "/v1/learning/decks").await.1;
    let deck = &list["decks"][0];
    assert_eq!((&deck["in_study_list"], &deck["revision"]), (&json!(true), &json!(0)));
    let study = format!("/v1/learning/decks/{}/control", deck["deck_id"].as_str().unwrap());
    let left = command(&app, &study, json!({"expected_revision":0,"in_study_list":false}), StatusCode::OK).await;
    assert_eq!(left, json!({"deck_id":deck["deck_id"],"revision":1,"in_study_list":false}));
    command(&app, &study, json!({"expected_revision":0,"in_study_list":true}), StatusCode::CONFLICT).await;
    command(&app, &study, json!({"expected_revision":1}), StatusCode::BAD_REQUEST).await;
    let foreign = "/v1/learning/decks/foreign-id/control";
    command(&app, foreign, json!({"expected_revision":0,"in_study_list":false}), StatusCode::NOT_FOUND).await;
    assert_eq!(get(&app, "/v1/learning/decks").await.1["decks"][0]["in_study_list"], false);
    command(&app, &study, json!({"expected_revision":1,"in_study_list":true}), StatusCode::OK).await;
    let resumed = command(&app, &path, json!({"expected_revision":1,"action":"resume"}), StatusCode::OK).await;
    assert_eq!(resumed["suspended"], false);
    assert!(resumed.get("buried_until").is_none());
    assert!(before["total_cards"].as_u64().unwrap() > 4);
    let after_restart = get(&app, "/v1/feed?request_id=p33-after-restart&limit=1").await.1;
    assert!(
        items.iter().all(|item| item["card"]["id"] != after_restart["items"][0]["card"]["id"]),
        "issuance fairness must survive database restart"
    );
    let reset = command(
        &app,
        "/v1/learning/preferences",
        json!({"expected_revision":1,"desired_retention":null}),
        StatusCode::OK,
    )
    .await;
    assert_eq!((&reset["revision"], &reset["effective_retention"]), (&json!(2), &json!(0.9)));
    assert!(reset.get("desired_retention").is_none());
    assert!(reset["new_cards_today"].is_u64());
    state.services.operations.close();
    state.services.operations.wait().await;
    drop(app);
    drop(state);
    tokio::fs::remove_dir_all(dir).await.unwrap();
}

/// 把一个卡组搬到另一个服务端：导出内容和进度，导入后恢复，收藏与间隔都还在。
#[tokio::test]
async fn deck_progress_follows_an_exported_deck() {
    let (from, st, from_dir) = app(DeploymentMode::SingleUser).await;
    let (_, info) = get(&from, "/v1/server-info").await;
    assert!(info["features"].as_array().unwrap().iter().any(|f| f == "study-progress-v1"));
    let (_, decks) = get(&from, "/v1/decks").await;
    let deck = decks[0]["id"].as_str().unwrap().to_owned();
    let (_, pack) = get(&from, &format!("/v1/decks/{deck}/export/portable?exclude_archived=true")).await;
    let (_, source) = get(&from, &format!("/v1/decks/{deck}/export")).await;
    let title = &pack["content"]["cards"][0]["front"]["title"];
    let card = source["cards"].as_array().unwrap().iter().find(|c| &c["front"]["title"] == title).unwrap();
    let card = card["id"].as_str().unwrap().to_owned();
    let owner = memoswish_core::Principal::local_owner("test");
    let now = chrono::Utc::now();
    let state = memoswish_core::repo::MemoryState {
        tenant_id: owner.tenant_id,
        user_id: owner.user_id,
        card_id: card,
        stability: 9.5,
        difficulty: 4.5,
        reps: 3,
        lapses: 1,
        exposures: 3,
        last_review: Some(now),
        due: Some(now + chrono::Duration::days(9)),
        starred: true,
        last_rating: Some(3),
    };
    st.repo.upsert_memory(&state).await.unwrap();
    let (status, mut progress) = get(&from, &format!("/v1/learning/decks/{deck}/progress")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(progress["cards"].as_array().unwrap().len(), 1);
    assert_eq!(progress["card_count"], pack["content"]["cards"].as_array().unwrap().len());
    assert_eq!(progress["cards"][0]["position"], 0);
    // 可移植内容包使用包内 ID，App 按序号换算。
    progress["cards"][0]["card_id"] = pack["content"]["cards"][0]["id"].clone();
    let title = title.clone();

    let (to, _, to_dir) = app(DeploymentMode::SingleUser).await;
    let (status, _, bytes) = send(&to, post_json("/v1/decks/import/portable", &pack, None)).await;
    assert_eq!(status, StatusCode::CREATED);
    let imported: Value = serde_json::from_slice(&bytes).unwrap();
    let copy = format!("/v1/learning/decks/{}/progress", imported["id"].as_str().unwrap());
    let receipt = command(&to, &copy, progress.clone(), StatusCode::OK).await;
    assert_eq!(receipt, json!({"restored": 1, "skipped": 0}));
    let (_, moved) = get(&to, &copy).await;
    for field in ["stability", "difficulty", "reps", "due", "last_review", "starred"] {
        assert_eq!(moved["cards"][0][field], progress["cards"][0][field], "{field}");
    }
    let (_, moved_cards) = get(&to, &format!("/v1/decks/{}/export", imported["id"].as_str().unwrap())).await;
    let moved_card = moved_cards["cards"].as_array().unwrap().iter().find(|c| c["id"] == moved["cards"][0]["card_id"]);
    assert_eq!(moved_card.unwrap()["front"]["title"], title);
    let again = command(&to, &copy, progress, StatusCode::OK).await;
    assert_eq!(again, json!({"restored": 0, "skipped": 1}));
    assert_eq!(get(&to, "/v1/learning/decks/missing/progress").await.0, StatusCode::NOT_FOUND);
    for dir in [from_dir, to_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
