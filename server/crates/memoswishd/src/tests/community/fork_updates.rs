use super::*;
use memoswish_core::content::CardMutation;
use memoswish_protocol::{
    CardDraft, CardFace, FeedbackBatch, PublicDeckDetail, RegisterRequest, SessionResponse, examples,
};

async fn account(state: &AppState, name: &str) -> SessionResponse {
    state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: format!("{name}@example.com"),
            password: "a sample phrase 123".into(),
            display_name: name.into(),
            tenant_name: None,
        })
        .await
        .unwrap()
}

async fn workspace(state: &AppState, name: &str) -> SessionResponse {
    let account = account(state, name).await;
    let memberships = state.services.auth.session_memberships(&account.access_token).await.unwrap();
    state.services.auth.select_session_workspace(&account.access_token, &memberships[0].tenant_id).await.unwrap()
}

async fn publish(
    app: &Router,
    author: &str,
    deck: &Deck,
    cards: &[&Card],
    previous: Option<&PublicDeckDetail>,
) -> PublicDeckDetail {
    let target = previous.map_or(
        json!({"action":"publish"}),
        |d| json!({"action":"update","public_deck_id":d.public_deck_id,"expected_version":d.public_version}),
    );
    let request = json!({
        "source_deck_id":deck.id,"source_deck_revision":1,"cards":cards.iter().map(|c| json!({
            "card_id":c.id,"revision":c.revision,
        })).collect::<Vec<_>>(),
        "target":target,"title":"Shell practice","description":"Sample exercises","tags":["linux"],"language":"en",
        "pseudonym":"Sample author","credits":format!("Edition {}. ", previous.map_or(1, |d| d.public_version + 1)) + &"Example exercise credits".repeat(410),"sources":[if previous.is_none() {"Original lesson"} else {"Revised lesson"}],
        "rights_statement":"Original writing","modification_note":"Exercise revision",
    });
    let (status, _, body) = send(app, post_json("/study/v1/community/proposals", &request, Some(author))).await;
    let proposal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let approval = json!({
        "proposal_id":proposal["receipt"]["proposal_id"],"snapshot_digest":proposal["receipt"]["snapshot_digest"],
        "license":"CC-BY-SA-4.0",
    });
    let (status, _, body) = send(app, post_json("/study/v1/community/approvals", &approval, Some(author))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

async fn edit(state: &AppState, tenant: &str, card: &Card, text: &str) -> Card {
    let mut draft: Value = serde_json::to_value(card).unwrap();
    draft["expected_revision"] = json!(card.revision);
    draft["front"]["title"] = json!(format!("{text} question"));
    draft["back"]["title"] = json!(format!("{text} answer"));
    let draft: CardDraft = serde_json::from_value(draft).unwrap();
    state.repo.mutate_cards(tenant, &[CardMutation::Draft { id: card.id.clone(), draft }]).await.unwrap().remove(0)
}

async fn authenticated_get(app: &Router, path: &str, token: &str) -> Value {
    let (status, _, bytes) = send(
        app,
        Request::get(path).header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

async fn fixture_exec(database: &str, statement: &str, deck: &str) {
    if database.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(database).await.unwrap();
        sqlx::query(statement).bind(deck).execute(&pool).await.unwrap();
        pool.close().await;
    } else {
        #[cfg(feature = "postgres")]
        {
            let pool = sqlx::PgPool::connect(database).await.unwrap();
            sqlx::query(statement).bind(deck).execute(&pool).await.unwrap();
            pool.close().await;
        }
    }
}

#[cfg(test)]
async fn fixture(database_url: Option<String>, limit: Option<i64>) -> (String, AppState, Router, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let cfg = Config {
        database_url,
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        community: crate::community::CommunityConfig {
            enabled: true,
            public_base_url: Some("https://example.com/study".into()),
            ..Default::default()
        },
        resource_policy: memoswish_auth::quota::ResourceLimits { monthly_card_writes: limit, ..Default::default() },
        ..Default::default()
    };
    let db = cfg.database_url();
    let state = AppState::build(cfg).await.unwrap();
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(state.clone()));
    (db, state, app, dir)
}

async fn enable_subscription(app: &Router, bearer: &str, public_deck_id: &str) {
    let mut request = post_json(
        "/study/v1/community/subscription",
        &json!({"public_deck_id": public_deck_id, "subscribed": true}),
        Some(bearer),
    );
    *request.method_mut() = axum::http::Method::PUT;
    assert!(send(app, request).await.0.is_success());
}

async fn queue_review(app: &Router, token: &str, deck: &str, ids: &[&str]) -> FeedbackBatch {
    let page = authenticated_get(app, &format!("/study/v1/feed?deck_id={deck}&limit=10"), token).await;
    let mut feedback = examples::sample_feedback_batch();
    assert!(feedback.events.len() >= ids.len());
    feedback.events.truncate(ids.len());
    feedback.session_id = page["session_id"].as_str().unwrap().into();
    for (event, id) in feedback.events.iter_mut().zip(ids) {
        let item = page["items"].as_array().unwrap().iter().find(|item| item["card"]["id"] == *id).unwrap();
        event.card_id = id.to_string();
        event.slot = item["slot"].as_u64().unwrap();
        event.delivery_id = item["delivery_id"].as_str().map(str::to_owned);
    }
    feedback
}

async fn submit_review(app: &Router, token: &str, feedback: &FeedbackBatch) -> Value {
    let response = send(app, post_json("/study/v1/feedback", &json!(feedback), Some(token))).await;
    assert_eq!(response.0, StatusCode::OK, "{}", String::from_utf8_lossy(&response.2));
    serde_json::from_slice(&response.2).unwrap()
}

async fn review(app: &Router, token: &str, deck: &str, ids: &[&str]) -> Value {
    let batch = queue_review(app, token, deck, ids).await;
    assert_eq!(submit_review(app, token, &batch).await["accepted"], ids.len());
    authenticated_get(app, "/study/v1/history", token).await
}

fn source_card(deck: &Deck, front: &str, back: &str) -> Card {
    Card {
        id: memoswish_core::ids::new_id(),
        deck_id: deck.id.clone(),
        front: CardFace { title: front.into(), ..Default::default() },
        back: CardFace { title: back.into(), ..Default::default() },
        tts: None,
        bgm: None,
        attributes: Default::default(),
        content: None,
        visual: Default::default(),
        ..examples::sample_card()
    }
}

async fn apply(app: &Router, token: &str, deck: &str, target: &PublicDeckDetail) -> Value {
    let command = json!({"deck_id":deck,"public_deck_id":target.public_deck_id,"public_version":target.public_version});
    let (status, _, body) = send(app, post_json("/study/v1/community/fork-updates", &command, Some(token))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn sqlite_community_fork_updates_preserve_learning() {
    scenario(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_updates_preserve_learning() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        scenario(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

#[cfg(test)]
async fn scenario(database_url: Option<String>) {
    let (_, state, app, dir) = fixture(database_url, Some(6)).await;
    let author = workspace(&state, "author").await;
    let learner = workspace(&state, "learner").await;
    let author_token = &author.access_token;
    let token = &learner.access_token;
    let author_tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let learner_tenant = &learner.workspace.as_ref().unwrap().tenant_id;
    let user = &learner.account.user_id;
    let deck = examples::sample_deck();
    let cards: Vec<_> = ["Change", "Keep", "Remove", "Same", "New", "Extra"]
        .into_iter()
        .map(|name| source_card(&deck, &format!("{name} question"), &format!("{name} answer")))
        .collect();
    state.repo.insert_deck_with_cards(author_tenant, &deck, &cards).await.unwrap();
    let v1 = publish(&app, author_token, &deck, &[&cards[0], &cards[1], &cards[2], &cards[3]], None).await;
    let path = format!("/study/v1/community/forks/{}", v1.public_deck_id);
    assert_eq!(authenticated_get(&app, &path, token).await, Value::Null);
    let fork = fork_public_deck(&state, &app, learner_tenant, token, &v1).await;
    let exact = format!("{path}?deck_id={fork}");
    assert_eq!(authenticated_get(&app, &exact, token).await["deck_id"], fork);
    assert_eq!(authenticated_get(&app, &exact, author_token).await, Value::Null);
    assert_eq!(authenticated_get(&app, &format!("{path}?deck_id=unknown"), token).await, Value::Null);

    let copied = state.repo.list_cards(learner_tenant, Some(&fork), 100, 0).await.unwrap();
    let find = |title: &str| copied.iter().find(|c| c.front.title == title).unwrap();
    let changing = find("Change question");
    let removing = find("Remove question");
    let edited = edit(&state, learner_tenant, find("Keep question"), "My correction").await;
    let same = find("Same question");

    let feed_path = format!("/study/v1/feed?deck_id={fork}&limit=10");
    let mut queued = queue_review(&app, token, &fork, &[&changing.id, &removing.id]).await;
    let delivery = queued.events.pop().unwrap();
    assert!(delivery.delivery_id.is_some());
    let late = memoswish_protocol::ImplicitFeedback {
        event_id: delivery.event_id,
        card_id: delivery.card_id,
        slot: delivery.slot,
        delivery_id: delivery.delivery_id,
        ..queued.events[0].clone()
    };
    assert_eq!(submit_review(&app, token, &queued).await["accepted"], 1);
    queued.events = vec![late];
    let history = authenticated_get(&app, "/study/v1/history", token).await;
    assert_eq!(history["items"].as_array().unwrap().len(), 1);
    let memory = |id| state.repo.get_memory(learner_tenant, user, id);
    let before_change = memory(&changing.id).await.unwrap().unwrap();
    assert!(memory(&removing.id).await.unwrap().is_none());

    let changed = edit(&state, author_tenant, &cards[0], "Upstream revision").await;
    let conflict = edit(&state, author_tenant, &cards[1], "Upstream correction").await;
    let mut members = vec![];
    for role in [memoswish_core::Role::Editor, memoswish_core::Role::Admin, memoswish_core::Role::Learner] {
        let account = account(&state, &format!("workspace-{}", role.as_str())).await;
        state.repo.membership_join(learner_tenant, &account.account.user_id, role).await.unwrap();
        let member = state.services.auth.select_session_workspace(&account.access_token, learner_tenant).await.unwrap();
        enable_subscription(&app, &account.access_token, &v1.public_deck_id).await;
        members.push((member, account));
    }
    let v2 = publish(&app, author_token, &deck, &[&cards[4], &conflict, &cards[3], &changed], Some(&v1)).await;
    let update_path = "/study/v1/community/fork-updates";
    let command = json!({"deck_id":fork,"public_deck_id":v1.public_deck_id,"public_version":v2.public_version});
    assert_eq!(send(&app, post_json(update_path, &command, Some(author_token))).await.0, StatusCode::NOT_FOUND);
    let period = memoswish_auth::quota::current_period();
    for (member, account) in &members {
        let bearer = &member.access_token;
        assert_eq!(send(&app, post_json(update_path, &command, Some(bearer))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(authenticated_get(&app, &exact, bearer).await["public_version"], 1);
        assert_eq!(
            authenticated_get(&app, "/study/v1/community/subscriptions", &account.access_token).await["items"][0]["has_new_version"],
            true,
        );
    }
    let principal = state.services.auth.authenticate(Some(token)).await.unwrap();
    let api_token =
        state.services.auth.create_api_token(&principal, "Updates", vec!["content:write".into()], None).await.unwrap();
    assert_eq!(send(&app, post_json(update_path, &command, Some(&api_token.plaintext))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(state.repo.get_usage(learner_tenant, "card_writes", &period).await.unwrap(), 4);
    assert_eq!(state.repo.get_card(learner_tenant, &changing.id).await.unwrap().unwrap(), *changing);
    assert_eq!(state.repo.get_card(learner_tenant, &removing.id).await.unwrap().unwrap(), *removing);
    let (first, repeat) = tokio::join!(
        send(&app, post_json(update_path, &command, Some(token))),
        send(&app, post_json(update_path, &command, Some(token))),
    );
    assert_eq!(first.0, StatusCode::OK, "{}", String::from_utf8_lossy(&first.2));
    assert_eq!(repeat.0, StatusCode::OK);
    assert_eq!(first.2, repeat.2);
    let receipt: Value = serde_json::from_slice(&first.2).unwrap();
    assert_eq!(
        receipt,
        json!({
            "deck_id":fork,"public_deck_id":v1.public_deck_id,"public_version":2,
            "updated":1,"added":1,"archived":1,"kept_local":1,
        })
    );
    assert_eq!(authenticated_get(&app, &path, token).await["public_version"], 2);
    let load = |id| state.repo.get_card(learner_tenant, id);
    let revised = load(&changing.id).await.unwrap().unwrap();
    assert_eq!(revised.front.title, "Upstream revision question");
    assert_eq!(revised.back.title, "Upstream revision answer");
    assert_eq!(revised.revision, changing.revision + 1);
    let archived = load(&removing.id).await.unwrap().unwrap();
    assert_eq!(archived.content.unwrap().publication, "archived");
    assert_eq!(load(&edited.id).await.unwrap().unwrap(), edited);
    assert_eq!(load(&same.id).await.unwrap().unwrap(), *same);
    assert_eq!(memory(&changing.id).await.unwrap().unwrap(), before_change);
    let mut unbound = queued.clone();
    unbound.events[0].event_id = "unbound-archive".into();
    unbound.events[0].delivery_id = None;
    unbound.events[0].slot = 999;
    assert_eq!(submit_review(&app, token, &unbound).await["rejected"][0]["reason"], "unknown card");
    let mut mismatched = queued.clone();
    mismatched.events[0].event_id = "mismatched-archive".into();
    mismatched.events[0].delivery_id = Some("wrong-delivery".into());
    assert_eq!(submit_review(&app, token, &mismatched).await["rejected"][0]["reason"], "invalid delivery binding",);
    assert_eq!(submit_review(&app, token, &queued).await["accepted"], 1);
    let retry = submit_review(&app, token, &queued).await;
    assert_eq!(retry["accepted"], 0);
    assert_eq!(retry["duplicates"], 1);
    assert_eq!(retry["rejected"], json!([]));
    let archived_memory = memory(&removing.id).await.unwrap().unwrap();
    assert_eq!(archived_memory.reps, 1);
    assert_eq!(archived_memory.exposures, 1);
    assert!(archived_memory.due.is_some());
    let after_history = authenticated_get(&app, "/study/v1/history", token).await;
    let entries = after_history["items"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.contains(&history["items"][0]));
    assert_eq!(entries.iter().find(|entry| entry["card_id"] == removing.id).unwrap()["archived"], true);

    let learning = authenticated_get(&app, &feed_path, token).await;
    let items = learning["items"].as_array().unwrap();
    assert!(items.iter().all(|item| item["card"]["id"] != removing.id));
    // App 2.25 先读投递卡的内嵌署名，只有摘要才读取卡组顶层通知。
    let retained = &items.iter().find(|item| item["card"]["id"] == same.id).unwrap()["card"];
    assert!(same.attributes["community_attribution"].is_string());
    assert_eq!(retained["attributes"]["community_origin"]["public_version"], 1);
    let mut old_attribution = json!(v1.snapshot.attribution);
    old_attribution["source_url"] = json!(format!("https://example.com/study/c/{}", v1.public_deck_id));
    assert_eq!(retained["attributes"]["community_attribution"], old_attribution);
    assert_eq!(retained["attributes"]["community_attribution"]["license"], "CC-BY-SA-4.0");
    assert_ne!(v1.snapshot.attribution.sources, v2.snapshot.attribution.sources);

    // 2.25 的资料库和收藏直接打开列表的卡片，冷启动时卡组通知只有 v2。
    let deck_path = format!("/study/v1/decks/{fork}");
    let favorite = json!({"operation_id":"favorite-retained","desired_state":true,"expected_revision":0});
    let favorite_path = format!("/study/v1/library/{}/favorite", same.id);
    assert_eq!(send(&app, post_json(&favorite_path, &favorite, Some(token))).await.0, StatusCode::OK);
    for path in ["/study/v1/library", "/study/v1/library?starred=true"] {
        let library = authenticated_get(&app, path, token).await;
        let entry = library["items"].as_array().unwrap().iter().find(|entry| entry["card"]["id"] == same.id).unwrap();
        assert_eq!(entry["favorite"]["starred"], true, "{path}");
        assert_eq!(entry["card"]["attributes"], retained["attributes"], "{path}");
    }
    for path in [format!("{deck_path}/cards"), format!("/study/v1/starred?deck_id={fork}")] {
        let cards = authenticated_get(&app, &path, token).await;
        let entry = cards.as_array().unwrap().iter().find(|card| card["id"] == same.id).unwrap();
        assert_eq!(entry["attributes"], retained["attributes"], "{path}");
    }
    let detail = authenticated_get(&app, &format!("/study/v1/cards/{}", same.id), token).await;
    assert_eq!(detail["revision"], same.revision);
    assert_eq!(detail["attributes"], retained["attributes"]);
    let revisions = authenticated_get(&app, &format!("/study/v1/content/cards/{}/revisions", same.id), token).await;
    assert!(
        revisions.as_array().unwrap().iter().any(|revision| revision["card"]["attributes"] == retained["attributes"])
    );
    assert_eq!(load(&same.id).await.unwrap().unwrap(), *same);

    let legacy_pack = authenticated_get(&app, &format!("/study/v1/decks/{fork}/export"), token).await;
    assert_eq!(legacy_pack["community_notice"]["origin"]["public_version"], 2);
    let pack = export_pack(&app, token, &fork, "portable").await;
    assert_eq!(pack["content"]["community_notice"]["origin"]["public_version"], 2);
    let export_cards = pack["content"]["cards"].as_array().unwrap();
    for version in [1, 2] {
        assert!(export_cards.iter().any(|card| {
            card["attributes"]["community_origin"]["public_version"] == version
                && card["attributes"]["community_attribution"].is_object()
        }));
    }

    let v3 = publish(&app, author_token, &deck, &[&cards[5], &conflict, &changed], Some(&v2)).await;
    let over_limit = json!({"deck_id":fork,"public_deck_id":v1.public_deck_id,"public_version":v3.public_version});
    assert_eq!(send(&app, post_json(update_path, &over_limit, Some(token))).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(authenticated_get(&app, &path, token).await["public_version"], 2);
    assert_eq!(load(&same.id).await.unwrap().unwrap(), *same);
    let cards = state.repo.list_cards(learner_tenant, Some(&fork), 100, 0).await.unwrap();
    assert_eq!(cards.len(), 5);
    assert!(!cards.iter().any(|c| c.front.title == "Extra question"));
    assert_eq!(state.repo.get_usage(learner_tenant, "card_writes", &period).await.unwrap(), 6);

    // 2.25 编辑器原样回传卡片属性，保存文本后仍以摘要存储旧版署名。
    let mut draft = detail;
    draft["expected_revision"] = json!(same.revision);
    draft["front"]["title"] = json!("Edited retained question");
    let save = serde_json::from_value(json!({"card":draft,"publish":true})).unwrap();
    let learner = state.services.auth.authenticate(Some(token)).await.unwrap();
    let mutation = CardMutation::Author { id: same.id.clone(), save: Box::new(save), observed_generation: None };
    let saved = state.repo.author_card(learner_tenant, &learner, &mutation, None).await.unwrap();
    assert_eq!(saved.front.title, "Edited retained question");
    assert_eq!(json!(saved.attributes), retained["attributes"]);
    let stored = load(&same.id).await.unwrap().unwrap();
    assert_eq!(stored.attributes, same.attributes);
    assert_eq!(stored.revision, same.revision + 1);
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

#[tokio::test]
async fn sqlite_community_fork_legacy_and_exact_copy() {
    legacy_and_exact_copy(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_legacy_and_exact_copy() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        legacy_and_exact_copy(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn legacy_and_exact_copy(database_url: Option<String>) {
    let (db, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let author_tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let mapped = workspace(&state, "mapped").await;
    let mapped_tenant = &mapped.workspace.as_ref().unwrap().tenant_id;
    let legacy = workspace(&state, "legacy").await;
    let legacy_tenant = &legacy.workspace.as_ref().unwrap().tenant_id;
    let source = examples::sample_deck();
    let cards = [
        source_card(&source, "HTTP status for Not Found?", "404"),
        source_card(&source, "Duplicate", "Same answer"),
        source_card(&source, "Duplicate", "Same answer"),
        source_card(&source, "Verified", "Same faces"),
        source_card(&source, "Meeting room?", "404"),
    ];
    state.repo.insert_deck_with_cards(author_tenant, &source, &cards).await.unwrap();
    let v1 = publish(&app, &author.access_token, &source, &[&cards[0], &cards[1], &cards[2], &cards[3]], None).await;
    let mapped_id = fork_public_deck(&state, &app, mapped_tenant, &mapped.access_token, &v1).await;
    let legacy_id = fork_public_deck(&state, &app, legacy_tenant, &legacy.access_token, &v1).await;
    fixture_exec(&db, "UPDATE community_forks SET card_map_json=NULL WHERE deck_id=$1", &legacy_id).await;

    let mapped_cards = state.repo.list_cards(mapped_tenant, Some(&mapped_id), 100, 0).await.unwrap();
    let reviewed = mapped_cards.iter().find(|c| c.front.title == cards[0].front.title).unwrap();
    let history = review(&app, &mapped.access_token, &mapped_id, &[&reviewed.id]).await;
    assert_eq!(history["items"][0]["card_id"], reviewed.id);
    let stable = mapped_cards.iter().find(|c| c.front.title == cards[3].front.title).unwrap();
    let legacy_cards = state.repo.list_cards(legacy_tenant, Some(&legacy_id), 100, 0).await.unwrap();
    let original = legacy_cards.iter().find(|c| c.front.title == cards[3].front.title).unwrap();
    let other_deck = examples::sample_deck();
    state.repo.insert_deck_with_cards(legacy_tenant, &other_deck, &[]).await.unwrap();
    let mut draft = serde_json::to_value(original).unwrap();
    draft["deck_id"] = json!(other_deck.id);
    let moved = state
        .repo
        .mutate_cards(
            legacy_tenant,
            &[CardMutation::Draft { id: original.id.clone(), draft: serde_json::from_value(draft).unwrap() }],
        )
        .await
        .unwrap()
        .remove(0);
    let mut draft = serde_json::to_value(original).unwrap();
    draft.as_object_mut().unwrap().remove("id");
    draft["attributes"]["local_note"] = json!("Independent card");
    draft["tags"] = json!(["independent"]);
    let authored = state
        .repo
        .mutate_cards(
            legacy_tenant,
            &[CardMutation::Draft { id: memoswish_core::ids::new_id(), draft: serde_json::from_value(draft).unwrap() }],
        )
        .await
        .unwrap()
        .remove(0);

    let v2 = publish(&app, &author.access_token, &source, &[&cards[4], &cards[2], &cards[3]], Some(&v1)).await;
    // 模拟失去源提案的历史公开快照。
    fixture_exec(&db, "DELETE FROM community_proposals WHERE tenant_id=$1", author_tenant).await;
    let receipt = apply(&app, &mapped.access_token, &mapped_id, &v2).await;
    assert_eq!(receipt["archived"], 3);
    assert_eq!(receipt["added"], 2);
    assert_eq!(receipt["updated"], 0);
    let now = state.repo.list_cards(mapped_tenant, Some(&mapped_id), 100, 0).await.unwrap();
    assert_eq!(now.len(), 6);
    let kept = now.iter().find(|c| c.id == reviewed.id).unwrap();
    assert_eq!(kept.front, reviewed.front);
    assert_eq!(kept.back, reviewed.back);
    assert_eq!(kept.content.as_ref().unwrap().publication, "archived");
    let replacement = now.iter().find(|c| c.front.title == cards[4].front.title).unwrap();
    assert_ne!(replacement.id, reviewed.id);
    assert!(state.repo.get_memory(mapped_tenant, &mapped.account.user_id, &replacement.id).await.unwrap().is_none());
    assert_eq!(now.iter().find(|c| c.id == stable.id).unwrap(), stable);
    let after = authenticated_get(&app, "/study/v1/history", &mapped.access_token).await;
    let mut archived_history = history;
    archived_history["items"][0]["archived"] = json!(true);
    archived_history["items"][0].as_object_mut().unwrap().remove("control");
    assert_eq!(after, archived_history);

    let receipt = apply(&app, &legacy.access_token, &legacy_id, &v2).await;
    assert_eq!(receipt["added"], 3);
    assert_eq!(receipt["updated"], 0);
    assert_eq!(receipt["archived"], 0);
    for card in [&authored, &moved] {
        assert_eq!(state.repo.get_card(legacy_tenant, &card.id).await.unwrap().as_ref(), Some(card));
    }

    edit(&state, mapped_tenant, replacement, "Divergent private content").await;
    for version in [&v2, &v1] {
        let separate = fork_public_deck(&state, &app, mapped_tenant, &mapped.access_token, version).await;
        assert_ne!(separate, mapped_id);
        let exact_cards = state.repo.list_cards(mapped_tenant, Some(&separate), 100, 0).await.unwrap();
        assert_eq!(exact_cards.len(), version.snapshot.cards.len());
        assert!(!exact_cards.iter().any(|card| card.front.title.starts_with("Divergent")));
        let retry = json!({"public_deck_id":version.public_deck_id,"public_version":version.public_version});
        let (status, _, bytes) =
            send(&app, post_json("/study/v1/community/forks", &retry, Some(&mapped.access_token))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["deck_id"], separate);
    }
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

#[tokio::test]
async fn sqlite_community_fork_portable_credits() {
    portable_credits(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_portable_credits() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        portable_credits(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn move_card(app: &Router, token: &str, card: &Card, deck: &str, include_attributes: bool) {
    let mut draft = serde_json::to_value(card).unwrap();
    draft["deck_id"] = json!(deck);
    draft["expected_revision"] = json!(card.revision);
    if !include_attributes {
        draft.as_object_mut().unwrap().remove("attributes");
    }
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"card_upsert","arguments":{"cards":[draft],"auto_tts":false},
    }});
    let mut request = post_json("/mcp", &call, Some(token));
    *request.uri_mut() = "/study/mcp".parse().unwrap();
    let (status, _, body) = send(app, request).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let response: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(response["result"]["isError"], false, "{response}");
}

async fn portable_credits(database_url: Option<String>) {
    let (db, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let learner = workspace(&state, "learner").await;
    let recipient = workspace(&state, "recipient").await;
    let source = examples::sample_deck();
    let cards: Vec<_> = ["First", "Second", "New"]
        .into_iter()
        .map(|name| source_card(&source, &format!("{name} question"), &format!("{name} answer")))
        .collect();
    state.repo.insert_deck_with_cards(&author.workspace.as_ref().unwrap().tenant_id, &source, &cards).await.unwrap();
    let v1 = publish(&app, &author.access_token, &source, &[&cards[0], &cards[1]], None).await;
    let fork =
        fork_public_deck(&state, &app, &learner.workspace.as_ref().unwrap().tenant_id, &learner.access_token, &v1)
            .await;
    let token = &recipient.access_token;
    let tenant = &recipient.workspace.as_ref().unwrap().tenant_id;
    let base_fork = fork_public_deck(&state, &app, tenant, token, &v1).await;
    let mut destination = examples::sample_deck();
    destination.id = memoswish_core::ids::new_id();
    state.repo.insert_deck_with_cards(tenant, &destination, &[]).await.unwrap();
    let mut credits = v1.snapshot.attribution.clone();
    credits.source_url = Some(format!("https://example.com/study/c/{}", v1.public_deck_id));
    let digest = memoswish_core::ids::sha256_hex(&serde_json::to_vec(&credits).unwrap());
    let base_card = state.repo.list_cards(tenant, Some(&base_fork), 1, 0).await.unwrap().remove(0);
    assert_eq!(base_card.attributes["community_attribution"], digest);
    move_card(&app, token, &base_card, &destination.id, false).await;
    assert!(state.repo.delete_deck(tenant, &base_fork).await.unwrap());
    let moved = authenticated_get(&app, &format!("/study/v1/cards/{}", base_card.id), token).await;
    assert_eq!(moved["attributes"]["community_attribution"], json!(credits));
    let exported = export_pack(&app, token, &destination.id, "portable").await;
    assert_eq!(exported["content"]["community_notices"][&digest]["attribution"], json!(credits));
    assert_eq!(import_pack(&app, token, &exported).await.card_count, 1);

    // 模拟旧服务器移动卡片后只在源卡组保留通知的存量数据。
    fixture_exec(&db, "UPDATE decks SET community_notice=NULL WHERE id=$1", &destination.id).await;
    for kind in ["", "portable"] {
        let exported = export_pack(&app, token, &destination.id, kind).await;
        let content = if kind.is_empty() { &exported } else { &exported["content"] };
        assert_eq!(content["cards"][0]["attributes"]["community_attribution"], digest);
        assert!(content.get("community_notices").is_none());
    }
    let legacy_moved = export_pack(&app, token, &destination.id, "portable").await;
    let reimported = import_pack(&app, token, &legacy_moved).await;
    let unresolved = state.repo.list_cards(tenant, Some(&reimported.id), 1, 0).await.unwrap().remove(0);
    assert_eq!(unresolved.attributes["community_attribution"], digest);

    let v2 = publish(&app, &author.access_token, &source, &[&cards[0], &cards[1], &cards[2]], Some(&v1)).await;
    let receipt = apply(&app, &learner.access_token, &fork, &v2).await;
    assert_eq!(receipt["updated"], 0);
    assert_eq!(receipt["added"], 1);
    let pack = export_pack(&app, &learner.access_token, &fork, "portable").await;
    let notice = json!({
        "origins":[{"public_deck_id":v1.public_deck_id,"public_version":1}],
        "attribution":credits,
    });
    assert_eq!(pack["content"]["community_notices"], json!({(&digest):notice}));
    assert_eq!(pack["content"]["community_notice"]["origin"]["public_version"], 2);
    let carrier = pack["content"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .position(|card| {
            card["attributes"]["community_origin"]["public_version"] == 1
                && card["attributes"]["community_attribution"].is_object()
        })
        .unwrap();
    let carrier_title = pack["content"]["cards"][carrier]["front"]["title"].as_str().unwrap();
    let mut damaged = pack.clone();
    damaged["content"]["community_notices"][&digest]["attribution"]["credits"] = json!("Altered credits");
    let request = post_json("/study/v1/decks/import/portable", &damaged, Some(token));
    assert_eq!(send(&app, request).await.0, StatusCode::BAD_REQUEST);
    let mut legacy = pack.clone();
    legacy["content"].as_object_mut().unwrap().remove("community_notices");
    let mut indexed = pack.clone();
    indexed["content"]["cards"][carrier]["attributes"]["community_attribution"] = json!(digest);
    let mut mismatched = indexed.clone();
    mismatched["content"]["community_notices"][&digest]["origins"][0]["public_version"] = json!(3);
    let mismatched_deck = import_pack(&app, token, &mismatched).await;
    let (_, _, stored) = state.repo.deck_notices(tenant, &mismatched_deck.id).await.unwrap();
    assert_eq!(json!(stored), mismatched["content"]["community_notices"]);
    let mut missing = indexed.clone();
    missing["content"].as_object_mut().unwrap().remove("community_notices");
    missing["content"]["cards"][carrier]["attributes"]["community_origin"] = json!("legacy origin");
    let missing_deck = import_pack(&app, token, &missing).await;
    let reexported = export_pack(&app, token, &missing_deck.id, "portable").await;
    assert!(reexported["content"]["cards"].as_array().unwrap().iter().any(|card| {
        card["attributes"]["community_origin"] == "legacy origin"
            && card["attributes"]["community_attribution"] == digest
    }));

    for input in [&pack, &indexed, &legacy] {
        let imported = import_pack(&app, token, input).await;
        let path = format!("/study/v1/decks/{}/cards", imported.id);
        let cards = authenticated_get(&app, &path, token).await;
        let retained: Vec<_> = cards
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["attributes"]["community_origin"]["public_version"] == 1)
            .collect();
        assert_eq!(retained.len(), 2);
        // 2.25 可直接读取卡片内的完整署名，无需理解新版便携包的摘要索引。
        for card in &retained {
            assert_eq!(card["attributes"]["community_attribution"], json!(credits));
        }
        let former_carrier = retained.iter().find(|card| card["front"]["title"] == carrier_title).unwrap();
        let delete = Request::delete(format!("/study/v1/cards/{}", former_carrier["id"].as_str().unwrap()))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, delete).await.0, StatusCode::NO_CONTENT);
        let again = export_pack(&app, token, &imported.id, "portable").await;
        assert_eq!(again["content"]["community_notices"], json!({(&digest):notice}));
        assert_eq!(again["content"]["cards"].as_array().unwrap().len(), 2);
        let reimported = import_pack(&app, token, &again).await;
        let remaining = authenticated_get(&app, &format!("/study/v1/decks/{}/cards", reimported.id), token).await;
        let remaining_v1: Vec<_> = remaining
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["attributes"]["community_origin"]["public_version"] == 1)
            .collect();
        assert_eq!(remaining_v1.len(), 1);
        assert_eq!(remaining_v1[0]["attributes"]["community_attribution"], json!(credits));
    }

    let imported = import_pack(&app, token, &pack).await;
    let cards = state.repo.list_cards(tenant, Some(&imported.id), 10, 0).await.unwrap();
    let carrier = cards.iter().find(|card| card.front.title == carrier_title).unwrap();
    let reference = cards.iter().find(|card| card.attributes["community_attribution"] == digest).unwrap();
    assert_eq!(carrier.attributes["community_attribution"], json!(credits));
    move_card(&app, token, carrier, &destination.id, false).await;
    move_card(&app, token, reference, &destination.id, true).await;
    assert!(state.repo.delete_deck(tenant, &imported.id).await.unwrap());
    let read = authenticated_get(&app, &format!("/study/v1/decks/{}/cards", destination.id), token).await;
    // 2.25 读取卡片内的署名，即使原卡组已删除。
    for card in [carrier, reference] {
        let moved = read.as_array().unwrap().iter().find(|item| item["id"] == card.id).unwrap();
        assert_eq!(moved["attributes"]["community_attribution"], json!(credits));
    }
    let stored = state.repo.get_card(tenant, &reference.id).await.unwrap().unwrap();
    assert_eq!(stored.attributes["community_attribution"], digest);
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

#[tokio::test]
async fn sqlite_community_fork_large_export() {
    large_export(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_large_export() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        large_export(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn large_export(database_url: Option<String>) {
    let (_, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let author_tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let learner = workspace(&state, "learner").await;
    let token = &learner.access_token;
    let tenant = &learner.workspace.as_ref().unwrap().tenant_id;
    let source = examples::sample_deck();
    let cards: Vec<_> =
        (0..600).map(|i| source_card(&source, &format!("Question {i}"), &format!("Answer {i}"))).collect();
    state.repo.insert_deck_with_cards(author_tenant, &source, &[]).await.unwrap();
    for card in &cards {
        state.repo.insert_card(author_tenant, card).await.unwrap();
    }
    let editions: Vec<Vec<_>> = cards.chunks(100).map(|batch| batch.iter().collect()).collect();
    let mut detail = publish(&app, &author.access_token, &source, &editions[0], None).await;
    let fork = fork_public_deck(&state, &app, tenant, token, &detail).await;
    let first = state.repo.list_cards(tenant, Some(&fork), 1, 0).await.unwrap().remove(0);
    // 复习实际投递的卡，避免依赖列表与信息流使用相同排序。
    let page = authenticated_get(&app, &format!("/study/v1/feed?deck_id={fork}&limit=10"), token).await;
    let reviewed = page["items"][0]["card"]["id"].as_str().unwrap();
    let mut feedback = examples::sample_feedback_batch();
    feedback.session_id = page["session_id"].as_str().unwrap().into();
    feedback.events.truncate(1);
    feedback.events[0].card_id = reviewed.into();
    feedback.events[0].slot = page["items"][0]["slot"].as_u64().unwrap();
    feedback.events[0].delivery_id = page["items"][0]["delivery_id"].as_str().map(str::to_owned);
    assert_eq!(send(&app, post_json("/study/v1/feedback", &json!(feedback), Some(token))).await.0, StatusCode::OK);
    let mut history = authenticated_get(&app, "/study/v1/history", token).await;
    let memory = state.repo.get_memory(tenant, &learner.account.user_id, reviewed).await.unwrap().unwrap();
    for edition in &editions[1..] {
        detail = publish(&app, &author.access_token, &source, edition, Some(&detail)).await;
        let receipt = apply(&app, token, &fork, &detail).await;
        assert_eq!(receipt["added"], 100);
        assert_eq!(receipt["archived"], 100);
    }
    let route = format!("/study/v1/decks/{fork}/export/portable");
    let request =
        Request::get(&route).header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap();
    assert_eq!(send(&app, request).await.0, StatusCode::NOT_IMPLEMENTED);
    let pack = export_pack(&app, token, &fork, "portable?exclude_archived=true").await;
    let contents = &pack["content"];
    let exported = contents["cards"].as_array().unwrap();
    assert_eq!(exported.len(), 100);
    assert!(exported.iter().all(|c| c["content"]["publication"] == "published"));
    assert_eq!(contents["community_notice"]["origin"]["public_version"], 6);
    let mut expected_attribution = json!(detail.snapshot.attribution);
    expected_attribution["source_url"] = json!(format!("https://example.com/study/c/{}", detail.public_deck_id));
    assert_eq!(contents["community_notice"]["attribution"], expected_attribution);
    assert!(exported.iter().any(|c| c["attributes"]["community_attribution"].is_object()));
    for args in [json!({"deck_id":fork}), json!({"deck_id":fork,"exclude_archived":true})] {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"deck_export_portable","arguments":args,
        }});
        let mut request = post_json("/mcp", &call, Some(token));
        *request.uri_mut() = "/study/mcp".parse().unwrap();
        let (status, _, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let response: Value = serde_json::from_slice(&body).unwrap();
        if args["exclude_archived"] == true {
            assert_eq!(response["result"]["isError"], false, "{response}");
            assert_eq!(response["result"]["structuredContent"], pack);
        } else {
            assert_eq!(response["result"]["isError"], true, "{response}");
            assert_eq!(response["result"]["content"][0]["text"], "[unsupported] unsupported operation");
        }
    }
    assert_eq!(state.repo.get_memory(tenant, &learner.account.user_id, reviewed).await.unwrap(), Some(memory));
    history["items"][0]["archived"] = json!(true);
    history["items"][0].as_object_mut().unwrap().remove("control");
    assert_eq!(authenticated_get(&app, "/study/v1/history", token).await, history);
    let archived = state.repo.get_card(tenant, &first.id).await.unwrap().unwrap();
    assert_eq!(archived.content.unwrap().publication, "archived");
    assert_eq!(archived.attributes["community_attribution"], first.attributes["community_attribution"]);
    // 现有归档可过滤；本地新增和未匹配的本地编辑均应计入未归档上限。
    let current = state.repo.list_cards(tenant, Some(&fork), 700, 0).await.unwrap();
    let find = |title: &str| current.iter().find(|c| c.front.title == title).unwrap();
    let dirty = edit(&state, tenant, find("Question 500"), "Locally edited").await;
    let stable = find("Question 501");
    let mut private_deck = examples::sample_deck();
    private_deck.id = fork.clone();
    for index in 0..400 {
        let local = source_card(&private_deck, &format!("Local question {index}"), "Local answer");
        state.repo.insert_card(tenant, &local).await.unwrap();
    }
    let export_active = "portable?exclude_archived=true";
    let before = export_pack(&app, token, &fork, export_active).await;
    assert_eq!(before["content"]["cards"].as_array().unwrap().len(), 500);
    assert_eq!(
        before["content"]["cards"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["attributes"]["community_attribution"].is_object())
            .count(),
        1,
    );

    let added = source_card(&source, "New question", "New answer");
    state.repo.insert_card(author_tenant, &added).await.unwrap();
    let revised = edit(&state, author_tenant, &cards[501], "Revised upstream").await;
    let edition: Vec<_> = [&added, &revised].into_iter().chain(cards[502..].iter()).collect();
    enable_subscription(&app, token, &detail.public_deck_id).await;
    let v7 = publish(&app, &author.access_token, &source, &edition, Some(&detail)).await;
    let command = json!({"deck_id":fork,"public_deck_id":v7.public_deck_id,"public_version":7});
    let period = memoswish_auth::quota::current_period();
    let usage = state.repo.get_usage(tenant, "card_writes", &period).await.unwrap();
    for _ in 0..2 {
        let (status, _, body) = send(&app, post_json("/study/v1/community/fork-updates", &command, Some(token))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", String::from_utf8_lossy(&body));
        let error: Value = serde_json::from_slice(&body).unwrap();
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("500") && message.contains("split"), "{error}");
    }
    let path = format!("/study/v1/community/forks/{}?deck_id={fork}", detail.public_deck_id);
    assert_eq!(authenticated_get(&app, &path, token).await["public_version"], 6);
    assert_eq!(
        authenticated_get(&app, "/study/v1/community/subscriptions", token).await["items"][0]["has_new_version"],
        true
    );
    assert_eq!(state.repo.get_usage(tenant, "card_writes", &period).await.unwrap(), usage);
    assert_eq!(state.repo.get_card(tenant, &stable.id).await.unwrap().as_ref(), Some(stable));
    assert_eq!(state.repo.get_card(tenant, &dirty.id).await.unwrap(), Some(dirty));
    let after = export_pack(&app, token, &fork, export_active).await;
    assert_eq!(after["content"]["cards"], before["content"]["cards"]);
    assert_eq!(after["content"]["community_notice"], before["content"]["community_notice"]);
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}
