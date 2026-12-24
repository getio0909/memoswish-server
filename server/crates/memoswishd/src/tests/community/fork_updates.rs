use super::*;
use memoswish_core::content::CardMutation;
use memoswish_protocol::{
    CardDraft, CardFace, ContentBlock, FeedbackBatch, PublicDeckDetail, RegisterRequest, SessionResponse, examples,
};

async fn account(state: &AppState, name: &str) -> SessionResponse {
    state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: format!("{name}@example.com"),
            password: "a sample phrase 123".into(),
            display_name: name.into(),
            consent: None,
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

async fn authored_deck(app: &Router, token: &str, title: &str) -> Deck {
    let body = json!({"title":title,"description":"","language":"en","tags":[]});
    let (status, _, bytes) = send(app, post_json("/study/v1/decks", &body, Some(token))).await;
    assert_eq!(status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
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
async fn sqlite_community_fork_preview_report_target() {
    preview_report_target(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_preview_report_target() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        preview_report_target(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn preview_report_target(database_url: Option<String>) {
    let (_, state, app, _) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let learner = workspace(&state, "learner").await;
    let author_tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let learner_tenant = &learner.workspace.as_ref().unwrap().tenant_id;
    let token = &learner.access_token;
    let deck = examples::sample_deck();
    let card = source_card(&deck, "Question", "Answer");
    state.repo.insert_deck_with_cards(author_tenant, &deck, std::slice::from_ref(&card)).await.unwrap();
    let published = publish(&app, &author.access_token, &deck, &[&card], None).await;
    let fork = fork_public_deck(&state, &app, learner_tenant, token, &published).await;
    let mapped = state.repo.list_cards(learner_tenant, Some(&fork), 10, 0).await.unwrap().remove(0);

    let mut custom = card;
    custom.deck_id.clone_from(&fork);
    custom.attributes.insert("community_origin".into(), mapped.attributes["community_origin"].clone());
    let target = json!({"public_deck_id":published.public_deck_id,"public_version":1,"card_id":"card-1"});
    custom.attributes.insert("community_report_target".into(), target.clone());
    state.repo.insert_card(learner_tenant, &custom).await.unwrap();

    let path = format!("/study/v1/feed?mode=preview&deck_id={fork}&limit=2");
    let preview = authenticated_get(&app, &path, token).await;
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["next_cursor"], "");
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["delivery_id"].is_null()));
    let mapped_item = items.iter().find(|item| item["card"]["id"] == mapped.id).unwrap();
    assert_eq!(mapped_item["community_report_target"], target);
    let custom_item = items.iter().find(|item| item["card"]["id"] == custom.id).unwrap();
    assert_eq!(custom_item["card"]["attributes"]["community_report_target"], target);
    assert!(custom_item["community_report_target"].is_null());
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
    let deck = authored_deck(&app, author_token, "Author shell notes").await;
    let mut cards: Vec<_> = ["Change", "Keep", "Remove", "Same", "New", "Extra"]
        .into_iter()
        .map(|name| source_card(&deck, &format!("{name} question"), &format!("{name} answer")))
        .collect();
    let shell = |source: &str| memoswish_protocol::ContentBlock::Code {
        language: "bash".into(),
        source: source.into(),
        highlight_lines: vec![],
    };
    cards[0].back.blocks.push(shell("find . -type f"));
    for card in &cards {
        state.repo.insert_card(author_tenant, card).await.unwrap();
    }
    let v1 = publish(&app, author_token, &deck, &[&cards[0], &cards[1], &cards[2], &cards[3]], None).await;
    let overlap_path =
        format!("/study/v1/community/fork-overlap?public_deck_id={}&public_version=1", v1.public_deck_id);
    assert_eq!(authenticated_get(&app, &overlap_path, token).await["decks"], json!([]));
    let duplicate = authored_deck(&app, token, "My other shell notes").await;
    let mut command_match = source_card(&duplicate, "Another prompt", "Another answer");
    command_match.back.blocks.push(shell("find   . -type f"));
    let prose_match = source_card(&duplicate, " SAME    QUESTION ", "SAME ANSWER");
    for card in [command_match, prose_match] {
        state.repo.insert_card(learner_tenant, &card).await.unwrap();
    }
    let overlap = authenticated_get(&app, &overlap_path, token).await;
    assert_eq!(
        overlap["decks"],
        json!([{
            "deck_id":duplicate.id,"title":"My other shell notes","matching_cards":2,"same_lineage":false
        }])
    );
    assert_eq!(overlap["target_card_count"], 4);
    assert_eq!(overlap["scan_limited"], false);
    let author_overlap = authenticated_get(&app, &overlap_path, author_token).await;
    assert_eq!(author_overlap["decks"].as_array().unwrap().len(), 1);
    assert_eq!(author_overlap["decks"][0]["deck_id"], deck.id);
    let path = format!("/study/v1/community/forks/{}", v1.public_deck_id);
    assert_eq!(authenticated_get(&app, &path, token).await, Value::Null);
    let fork = fork_public_deck(&state, &app, learner_tenant, token, &v1).await;
    assert_eq!(authenticated_get(&app, &overlap_path, token).await, overlap);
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
    let mut draft = serde_json::to_value(&changed).unwrap();
    draft["expected_revision"] = json!(changed.revision);
    draft["back"]["blocks"] = json!([shell("find . -type d")]);
    let changed = state
        .repo
        .mutate_cards(
            author_tenant,
            &[CardMutation::Draft { id: changed.id.clone(), draft: serde_json::from_value(draft).unwrap() }],
        )
        .await
        .unwrap()
        .remove(0);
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
    let mut command = json!({"deck_id":fork,"public_deck_id":v1.public_deck_id,"public_version":v2.public_version});
    let diff_path = format!(
        "/study/v1/community/fork-diff?deck_id={fork}&public_deck_id={}&public_version={}",
        v1.public_deck_id, v2.public_version
    );
    let read = |path: String, token: Option<&str>| {
        let request = Request::get(path);
        let request = if let Some(token) = token {
            request.header(header::AUTHORIZATION, format!("Bearer {token}"))
        } else {
            request
        };
        send(&app, request.body(Body::empty()).unwrap())
    };
    assert_eq!(read(diff_path.clone(), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(read(overlap_path.clone(), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(read(diff_path.clone(), Some(author_token)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(read(format!("{diff_path}&limit=21"), Some(token)).await.0, StatusCode::BAD_REQUEST);
    let first_page = authenticated_get(&app, &format!("{diff_path}&limit=2"), token).await;
    assert_eq!(first_page["from_version"], 1);
    for key in ["added", "edited", "archived", "kept_local", "unchanged"] {
        assert_eq!(first_page[key], 1, "{key}");
    }
    assert_eq!(first_page["entries"][0]["kind"], "added");
    assert_eq!(first_page["entries"][1]["kind"], "kept_local");
    assert_eq!(first_page["entries"][1]["title"], "My correction question");
    let next_path = format!("{diff_path}&limit=2&cursor={}", first_page["next_cursor"].as_str().unwrap());
    let second_page = authenticated_get(&app, &next_path, token).await;
    assert_eq!(first_page["preview_token"], second_page["preview_token"]);
    assert_eq!(second_page["entries"][0]["kind"], "edited");
    assert_eq!(second_page["entries"][0]["changes"][1]["before"][1], json!({"text":"find . -type f","code":true}));
    assert_eq!(second_page["entries"][0]["changes"][1]["after"][1], json!({"text":"find . -type d","code":true}));
    assert_eq!(second_page["entries"][1]["kind"], "archived");
    assert_eq!(second_page["next_cursor"], Value::Null);
    let edited = edit(&state, learner_tenant, &edited, "New local correction").await;
    assert_eq!(read(next_path, Some(token)).await.0, StatusCode::CONFLICT);
    command["preview_token"] = first_page["preview_token"].clone();
    assert_eq!(send(&app, post_json(update_path, &command, Some(token))).await.0, StatusCode::CONFLICT);
    command["preview_token"] = authenticated_get(&app, &diff_path, token).await["preview_token"].clone();
    assert_eq!(send(&app, post_json(update_path, &command, Some(author_token))).await.0, StatusCode::NOT_FOUND);
    let period = memoswish_auth::quota::current_period();
    for (member, account) in &members {
        let bearer = &member.access_token;
        assert_eq!(read(diff_path.clone(), Some(bearer)).await.0, StatusCode::FORBIDDEN);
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
    assert_eq!(read(diff_path.clone(), Some(&api_token.plaintext)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(read(overlap_path.clone(), Some(&api_token.plaintext)).await.0, StatusCode::FORBIDDEN);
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
    // 历史条目显示卡片当前的标题，其余字段不随来源更新改变。
    let mut earlier = history["items"][0].clone();
    assert_eq!(earlier["card_id"], changing.id);
    earlier["card_title"] = json!(revised.front.title);
    assert!(entries.contains(&earlier));
    assert_eq!(entries.iter().find(|entry| entry["card_id"] == removing.id).unwrap()["archived"], true);

    let learning = authenticated_get(&app, &feed_path, token).await;
    let items = learning["items"].as_array().unwrap();
    assert!(items.iter().all(|item| item["card"]["id"] != removing.id));
    // App 2.25 先读投递卡的内嵌署名，只有摘要才读取卡组顶层通知。
    let retained_item = items.iter().find(|item| item["card"]["id"] == same.id).unwrap();
    let retained = &retained_item["card"];
    assert!(same.attributes["community_attribution"].is_string());
    assert_eq!(retained["attributes"]["community_origin"]["public_version"], 1);
    let mut old_attribution = json!(v1.snapshot.attribution);
    old_attribution["source_url"] = json!(format!("https://example.com/study/c/{}", v1.public_deck_id));
    assert_eq!(retained["attributes"]["community_attribution"], old_attribution);
    assert_eq!(retained["attributes"]["community_attribution"]["license"], "CC-BY-SA-4.0");
    assert_ne!(v1.snapshot.attribution.sources, v2.snapshot.attribution.sources);
    let retained_attributes = retained["attributes"].clone();
    assert!(!retained_attributes.as_object().unwrap().contains_key("community_report_target"));
    assert_eq!(
        retained_item["community_report_target"],
        json!({"public_deck_id":v1.public_deck_id,"public_version":1,"card_id":"card-4"})
    );

    // 2.25 的资料库和收藏直接打开列表的卡片，冷启动时卡组通知只有 v2。
    let deck_path = format!("/study/v1/decks/{fork}");
    let favorite = json!({"operation_id":"favorite-retained","desired_state":true,"expected_revision":0});
    let favorite_path = format!("/study/v1/library/{}/favorite", same.id);
    assert_eq!(send(&app, post_json(&favorite_path, &favorite, Some(token))).await.0, StatusCode::OK);
    for path in ["/study/v1/library", "/study/v1/library?starred=true"] {
        let library = authenticated_get(&app, path, token).await;
        let entry = library["items"].as_array().unwrap().iter().find(|entry| entry["card"]["id"] == same.id).unwrap();
        assert_eq!(entry["favorite"]["starred"], true, "{path}");
        assert_eq!(entry["card"]["attributes"], retained_attributes, "{path}");
    }
    for path in [format!("{deck_path}/cards"), format!("/study/v1/starred?deck_id={fork}")] {
        let cards = authenticated_get(&app, &path, token).await;
        let entry = cards.as_array().unwrap().iter().find(|card| card["id"] == same.id).unwrap();
        assert_eq!(entry["attributes"], retained_attributes, "{path}");
    }
    let detail = authenticated_get(&app, &format!("/study/v1/cards/{}", same.id), token).await;
    assert_eq!(detail["revision"], same.revision);
    assert_eq!(detail["attributes"], retained_attributes);
    let revisions = authenticated_get(&app, &format!("/study/v1/content/cards/{}/revisions", same.id), token).await;
    assert!(revisions.as_array().unwrap().iter().any(|revision| revision["card"]["attributes"] == retained_attributes));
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
    assert_eq!(json!(saved.attributes), retained_attributes);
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
    let diff = authenticated_get(
        &app,
        &format!(
            "/study/v1/community/fork-diff?deck_id={mapped_id}&public_deck_id={}&public_version=2",
            v1.public_deck_id
        ),
        &mapped.access_token,
    )
    .await;
    assert_eq!(diff["archived"], 1);
    assert_eq!(diff["added"], 2);
    assert_eq!(diff["kept_local"], 2);
    assert_eq!(diff["unchanged"], 1);
    let receipt = apply(&app, &mapped.access_token, &mapped_id, &v2).await;
    assert_eq!(receipt["archived"], 1);
    assert_eq!(receipt["kept_local"], 2);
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
    for duplicate in mapped_cards.iter().filter(|c| c.front.title == "Duplicate") {
        assert_eq!(now.iter().find(|c| c.id == duplicate.id).unwrap(), duplicate);
    }
    let after = authenticated_get(&app, "/study/v1/history", &mapped.access_token).await;
    let mut archived_history = history;
    archived_history["items"][0]["archived"] = json!(true);
    archived_history["items"][0].as_object_mut().unwrap().remove("control");
    assert_eq!(after, archived_history);

    let diff = authenticated_get(
        &app,
        &format!(
            "/study/v1/community/fork-diff?deck_id={legacy_id}&public_deck_id={}&public_version=2",
            v1.public_deck_id,
        ),
        &legacy.access_token,
    )
    .await;
    assert_eq!(diff["legacy_untracked"], true);
    assert_eq!(diff["added"], v2.snapshot.cards.len());
    assert_eq!(diff["archived"], 0);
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

#[tokio::test]
async fn sqlite_community_overlap_is_account_scoped() {
    overlap_scope_scenario(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_overlap_is_account_scoped() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        overlap_scope_scenario(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn overlap_scope_scenario(database_url: Option<String>) {
    let (db, state, app, dir) = fixture(database_url, None).await;
    let owner = workspace(&state, "owner").await;
    let tenant = &owner.workspace.as_ref().unwrap().tenant_id;
    let owner_token = &owner.access_token;
    let editor = account(&state, "editor").await;
    state.repo.membership_join(tenant, &editor.account.user_id, memoswish_core::Role::Editor).await.unwrap();
    let editor = state.services.auth.select_session_workspace(&editor.access_token, tenant).await.unwrap();
    let editor_token = &editor.access_token;
    let source = authored_deck(&app, owner_token, "Owner source").await;
    let editor_notes = authored_deck(&app, editor_token, "Editor notes").await;

    let mut math = source_card(&source, "", "Square of x");
    math.front.blocks.push(ContentBlock::Math { latex: "x^2".into(), display: true });
    let mut shell = source_card(&source, "Show two lines", "Sample shell command");
    shell.back.blocks.push(ContentBlock::Code {
        language: "bash".into(),
        source: "echo one\necho two".into(),
        highlight_lines: vec![1],
    });
    for card in [&math, &shell] {
        state.repo.insert_card(tenant, card).await.unwrap();
    }
    let version = publish(&app, owner_token, &source, &[&math, &shell], None).await;
    assert!(matches!(version.snapshot.cards[0].front[0], memoswish_protocol::PublicBlock::Math { .. }));

    let unknown = Deck { id: memoswish_core::ids::new_id(), title: "Unknown legacy deck".into(), ..source.clone() };
    for deck in [&editor_notes, &unknown] {
        if deck.id == unknown.id {
            state.repo.insert_deck(tenant, deck).await.unwrap();
        }
        let card = Card { id: memoswish_core::ids::new_id(), deck_id: deck.id.clone(), ..shell.clone() };
        state.repo.insert_card(tenant, &card).await.unwrap();
    }

    let path = format!("/study/v1/community/fork-overlap?public_deck_id={}&public_version=1", version.public_deck_id,);
    let overlap_deck = |id: &str, title: &str, matching: u32, lineage: bool| json!({"deck_id":id,"title":title,"matching_cards":matching,"same_lineage":lineage});
    let owner_source = overlap_deck(&source.id, &source.title, 1, true);
    let editor_match = overlap_deck(&editor_notes.id, &editor_notes.title, 1, false);
    assert_eq!(authenticated_get(&app, &path, owner_token).await["decks"], json!([owner_source]));
    assert_eq!(authenticated_get(&app, &path, editor_token).await["decks"], json!([editor_match]));

    let owner_fork = fork_public_deck(&state, &app, tenant, owner_token, &version).await;
    assert_eq!(authenticated_get(&app, &path, owner_token).await["decks"], json!([owner_source]));

    // 模拟已有可验证归属的副本，覆盖同源查询对两个账户的隔离。
    fixture_exec(
        &db,
        "UPDATE decks SET community_notice=(SELECT community_notice FROM decks WHERE title='Owner source') WHERE id=$1",
        &owner_fork,
    )
    .await;
    let overlap = authenticated_get(&app, &path, owner_token).await;
    assert_eq!(overlap["target_card_count"], 2);
    assert_eq!(overlap["scan_limited"], false);
    assert_eq!(overlap["more_matches"], false);
    assert_eq!(overlap["decks"], json!([overlap_deck(&owner_fork, &version.snapshot.title, 2, true), owner_source]));
    assert_eq!(authenticated_get(&app, &path, editor_token).await["decks"], json!([editor_match]));

    // 升级前复制卡组时不写入通知列。
    fixture_exec(&db, "UPDATE decks SET community_notice=NULL WHERE id=$1", &owner_fork).await;
    assert_eq!(authenticated_get(&app, &path, owner_token).await["decks"], json!([owner_source]));
    let command = json!({"public_deck_id":version.public_deck_id,"public_version":version.public_version});
    let period = memoswish_auth::quota::current_period();
    let usage = state.repo.get_usage(tenant, "card_writes", &period).await.unwrap();
    let (status, _, body) = send(&app, post_json("/study/v1/community/forks", &command, Some(owner_token))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let receipt: memoswish_protocol::CommunityForkReceipt = serde_json::from_slice(&body).unwrap();
    assert_eq!(receipt.deck_id, owner_fork);
    assert_eq!(state.repo.get_usage(tenant, "card_writes", &period).await.unwrap(), usage);
    assert_eq!(authenticated_get(&app, &path, owner_token).await["decks"], json!([owner_source]));

    let mut draft = serde_json::to_value(&shell).unwrap();
    draft["expected_revision"] = json!(shell.revision);
    draft["back"]["blocks"][0]["language"] = json!("sh");
    draft["back"]["blocks"][0]["highlight_lines"] = json!([2]);
    let revised = state
        .repo
        .mutate_cards(tenant, &[CardMutation::Draft { id: shell.id, draft: serde_json::from_value(draft).unwrap() }])
        .await
        .unwrap()
        .remove(0);
    let next = publish(&app, owner_token, &source, &[&math, &revised], Some(&version)).await;
    let diff = authenticated_get(
        &app,
        &format!(
            "/study/v1/community/fork-diff?deck_id={owner_fork}&public_deck_id={}&public_version={}",
            next.public_deck_id, next.public_version,
        ),
        owner_token,
    )
    .await;
    assert_eq!(diff["edited"], 1);
    assert_eq!(diff["unchanged"], 1);
    assert_eq!(
        diff["entries"][0]["changes"],
        json!([{
            "field":"back",
            "before":[{"text":"language: bash","code":false},{"text":"highlight lines: [1]","code":false}],
            "after":[{"text":"language: sh","code":false},{"text":"highlight lines: [2]","code":false}]
        }])
    );
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn sqlite_pronunciation_survives_publication_copy_update_and_portable_import() {
    pronunciation_roundtrip(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_pronunciation_survives_publication_copy_update_and_portable_import() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        pronunciation_roundtrip(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn pronunciation_roundtrip(database_url: Option<String>) {
    let (_, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let learner = workspace(&state, "learner").await;
    let token = &learner.access_token;
    let author_tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let tenant = &learner.workspace.as_ref().unwrap().tenant_id;
    let deck = authored_deck(&app, &author.access_token, "Vocabulary").await;
    let mut card = source_card(&deck, "represent", "代作代表");
    card.front.title_lang = Some("en-US".into());
    card.front.subtitle = Some("IPA: /ˌreprɪˈzent/".into());
    card.back.title_lang = Some("zh-CN".into());
    card.back.blocks = vec![
        ContentBlock::Text {
            text: "I represent my team.".into(),
            lang: Some("en-US".into()),
            pronunciation_audio: None,
        },
        ContentBlock::Quote {
            text: "She represents the class.".into(),
            lang: Some("en-GB".into()),
            pronunciation_audio: None,
            source: Some("Lesson notes".into()),
        },
        ContentBlock::text("她代表全班。"),
    ];
    card.tts = examples::sample_card().tts;
    state.repo.insert_card(author_tenant, &card).await.unwrap();
    let published = publish(&app, &author.access_token, &deck, &[&card], None).await;
    let public = json!(published.snapshot.cards[0]);
    assert_eq!(public["front"][0]["title_lang"], "en-US");
    assert_eq!(public["front"][1], json!({"type": "text", "text": "IPA: /ˌreprɪˈzent/"}));
    assert_eq!(public["back"][0]["title_lang"], "zh-CN");
    assert_eq!(public["back"][1]["lang"], "en-US");
    assert_eq!(public["back"][2]["lang"], "en-GB");
    assert!(public["back"][3].get("lang").is_none());

    let fork = fork_public_deck(&state, &app, tenant, token, &published).await;
    let original = state.repo.list_cards(tenant, Some(&fork), 10, 0).await.unwrap().remove(0);
    assert_eq!(original.front, card.front);
    assert_eq!(original.back, card.back);
    let search = authenticated_get(&app, "/study/v1/community/decks?q=represents", token).await;
    let evidence = search["items"][0]["search_match"].clone();
    assert_eq!(evidence["matching_card_count"], 1);
    assert_eq!(evidence["snippets"][0], "She represents the class.");
    let tag_only = authenticated_get(&app, "/study/v1/community/decks?q=en-GB", token).await;
    assert_eq!(tag_only["items"], json!([]));

    let mut raw = json!(card);
    raw["expected_revision"] = json!(card.revision);
    raw["front"]["title_lang"] = json!("en-GB");
    raw["back"]["blocks"][0]["lang"] = json!("en-GB");
    let draft = serde_json::from_value(raw).unwrap();
    let changed = state
        .repo
        .mutate_cards(author_tenant, &[CardMutation::Draft { id: card.id.clone(), draft }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(changed.tts, card.tts);
    assert_eq!(state.repo.get_card(author_tenant, &card.id).await.unwrap().unwrap().tts, card.tts);
    let next = publish(&app, &author.access_token, &deck, &[&changed], Some(&published)).await;
    let applied = apply(&app, token, &fork, &next).await;
    assert_eq!(applied["public_version"], 2);
    let updated = state.repo.list_cards(tenant, Some(&fork), 10, 0).await.unwrap().remove(0);
    assert_eq!(updated.id, original.id);
    assert_eq!(updated.front, changed.front);
    assert_eq!(updated.back, changed.back);
    let search = authenticated_get(&app, "/study/v1/community/decks?q=represents", token).await;
    assert_eq!(search["items"][0]["search_match"], evidence);

    let legacy = export_pack(&app, token, &fork, "").await;
    assert_eq!(legacy["cards"][0]["front"], json!(changed.front));
    assert_eq!(legacy["cards"][0]["back"], json!(changed.back));
    let imported = export_and_import(&app, token, &fork).await;
    let restored = state.repo.list_cards(tenant, Some(&imported.id), 10, 0).await.unwrap().remove(0);
    assert_eq!(restored.front, changed.front);
    assert_eq!(restored.back, changed.back);
    let renamed = edit(&state, author_tenant, &changed, "Changed narration").await;
    assert!(renamed.tts.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn sqlite_recorded_pronunciation_roundtrip() {
    recorded_pronunciation_roundtrip(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_recorded_pronunciation_roundtrip() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        recorded_pronunciation_roundtrip(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

// MPEG-1 Layer III，44.1 kHz，32 kbps，静音帧。无需外部解码器或测试音频文件。
fn silent_mp3(frames: usize) -> Vec<u8> {
    let mut frame = [0; 104];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x10, 0xc4]);
    frame.repeat(frames)
}

async fn upload_clip(app: &Router, token: &str, content_type: &str, bytes: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let path = "/v1/media/pronunciation";
    let request = Request::post(format!("/study{path}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .unwrap();
    let (status, _, body) = send(app, request).await;
    (status, body)
}

async fn save_recorded(app: &Router, token: &str, draft: &Value) -> (StatusCode, Vec<u8>) {
    let (status, _, bytes) =
        send(app, post_json("/study/v1/content/cards", &json!({"card": draft, "publish": true}), Some(token))).await;
    (status, bytes)
}

async fn recorded_pronunciation_roundtrip(database_url: Option<String>) {
    let (_, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let learner = workspace(&state, "learner").await;
    let author_token = &author.access_token;
    let token = &learner.access_token;
    let tenant = &learner.workspace.as_ref().unwrap().tenant_id;
    let deck = authored_deck(&app, author_token, "Vocabulary").await;
    let first_bytes = silent_mp3(8);
    let next_bytes = silent_mp3(9);
    let (status, first) = upload_clip(&app, author_token, "audio/mpeg", first_bytes.clone()).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&first));
    let first: Value = serde_json::from_slice(&first).unwrap();
    let (status, second) = upload_clip(&app, author_token, "audio/mpeg", next_bytes.clone()).await;
    assert!(status.is_success());
    let second: Value = serde_json::from_slice(&second).unwrap();
    for (mime, bytes) in [
        ("audio/wav", first_bytes.clone()),
        ("audio/ogg", first_bytes.clone()),
        ("audio/mpeg", b"not an MP3".to_vec()),
        ("audio/mpeg", silent_mp3(600)),
        ("audio/mpeg", vec![0; 200 * 1024 + 1]),
    ] {
        let (status, body) = upload_clip(&app, author_token, mime, bytes).await;
        assert!(status.is_client_error(), "{status} {}", String::from_utf8_lossy(&body));
    }
    let mut draft = json!({
        "deck_id": deck.id,
        "front": { "title": "represent", "title_lang": "en-US", "title_pronunciation_audio": first },
        "back": {"blocks": [
            {"type":"text", "text":"I represent my team.", "lang":"en-US", "pronunciation_audio": first},
            {"type":"quote", "text":"She represents the class.", "lang":"en-US", "pronunciation_audio": first},
        ]},
    });
    let foreign = authored_deck(&app, token, "Another workspace").await;
    let mut invalid = draft.clone();
    invalid["deck_id"] = json!(foreign.id);
    assert!(save_recorded(&app, token, &invalid).await.0.is_client_error());
    invalid = draft.clone();
    invalid["front"].as_object_mut().unwrap().remove("title_lang");
    assert!(save_recorded(&app, author_token, &invalid).await.0.is_client_error());
    let (status, bytes) = save_recorded(&app, author_token, &draft).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
    let card: Card = serde_json::from_slice(&bytes).unwrap();
    draft["id"] = json!(card.id);
    draft["expected_revision"] = json!(card.revision);
    draft["front"].as_object_mut().unwrap().retain(|key, _| key == "title");
    for block in draft["back"]["blocks"].as_array_mut().unwrap() {
        block.as_object_mut().unwrap().retain(|key, _| key == "type" || key == "text");
    }
    let (status, bytes) = save_recorded(&app, author_token, &draft).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
    let preserved: Card = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(preserved.front, card.front);
    assert_eq!(preserved.back, card.back);
    let read = authenticated_get(&app, &format!("/study/v1/cards/{}", card.id), author_token).await;
    assert_eq!(read["front"]["title_pronunciation_audio"]["sha256"], first["sha256"]);

    let published = publish(&app, author_token, &deck, &[&preserved], None).await;
    let public_ref = published.snapshot.cards[0].front[0].pronunciation_audio().unwrap();
    assert!(!json!(published.snapshot).to_string().contains("tenants/"));
    let public_path = format!(
        "/v1/community/decks/{}/versions/{}/pronunciation/{}",
        published.public_deck_id, published.public_version, public_ref.key,
    );
    assert_eq!(public_path, public_ref.url);
    let url = format!("/study{public_path}");
    let (status, headers, bytes) = send(&app, get(&url)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(headers[header::CONTENT_TYPE], "audio/mpeg");
    assert_eq!(bytes, first_bytes);
    let share = send(&app, get(&format!("/study/c/{}", published.public_deck_id))).await;
    assert_eq!(share.0, StatusCode::OK);
    assert!(String::from_utf8(share.2).unwrap().contains(&format!("..{}", public_ref.url)));
    let fork = fork_public_deck(&state, &app, tenant, token, &published).await;
    let copy = state.repo.list_cards(tenant, Some(&fork), 10, 0).await.unwrap().remove(0);
    assert!(
        copy.front
            .title_pronunciation_audio
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .key
            .starts_with(&format!("tenants/{tenant}/"))
    );

    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"card_upsert","arguments":{"auto_tts":false,"cards":[{
            "deck_id":foreign.id,
            "front":{"title":"represent","title_lang":"en-US","title_pronunciation_audio":copy.front.title_pronunciation_audio}
        }]},
    }});
    let mut request = post_json("/mcp", &call, Some(token));
    *request.uri_mut() = "/study/mcp".parse().unwrap();
    let (status, _, bytes) = send(&app, request).await;
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["result"]["isError"], false, "{response}");
    let mcp_card = state.repo.list_cards(tenant, Some(&foreign.id), 10, 0).await.unwrap().remove(0);
    assert_eq!(mcp_card.front.title_pronunciation_audio, copy.front.title_pronunciation_audio);

    draft["expected_revision"] = json!(preserved.revision);
    draft["front"]["title_pronunciation_audio"] = second.clone();
    draft["back"]["blocks"][0]["pronunciation_audio"] = Value::Null;
    draft["back"]["blocks"][1]["text"] = json!("A new version of this example.");
    let (status, bytes) = save_recorded(&app, author_token, &draft).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
    let changed: Card = serde_json::from_slice(&bytes).unwrap();
    assert!(changed.back.blocks.iter().all(|b| b.pronunciation_audio().is_none()));
    let next = publish(&app, author_token, &deck, &[&changed], Some(&published)).await;
    let diff = authenticated_get(
        &app,
        &format!(
            "/study/v1/community/fork-diff?deck_id={fork}&public_deck_id={}&public_version=2",
            published.public_deck_id,
        ),
        token,
    )
    .await;
    assert!(diff.to_string().contains("pronunciation audio changed"));
    assert_eq!(apply(&app, token, &fork, &next).await["updated"], 1);
    let updated = state.repo.list_cards(tenant, Some(&fork), 10, 0).await.unwrap().remove(0);
    assert_eq!(updated.id, copy.id);
    assert_eq!(updated.front.title_pronunciation_audio.as_ref().unwrap().as_ref().unwrap().sha256, second["sha256"]);
    let pack = export_pack(&app, token, &fork, "portable").await;
    assert_eq!(pack["media"].as_array().unwrap().len(), 1);
    assert_eq!(pack["media"][0]["sha256"], second["sha256"]);
    let imported = export_and_import(&app, token, &fork).await;
    let restored = authenticated_get(&app, &format!("/study/v1/decks/{}/cards", imported.id), token).await;
    let restored_url = restored[0]["front"]["title_pronunciation_audio"]["url"].as_str().unwrap();

    let command = json!({"public_deck_id":published.public_deck_id, "expected_version":2});
    assert!(send(&app, post_json("/study/v1/community/unpublish", &command, Some(author_token))).await.0.is_success());
    assert_eq!(send(&app, get(&url)).await.0, StatusCode::NOT_FOUND);
    let request = Request::get(format!("/study{restored_url}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, _, bytes) = send(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, next_bytes);
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn sqlite_reference_only_deckpack_validates_recordings_in_rest_and_mcp() {
    reference_only_deckpack_validates_recordings(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_reference_only_deckpack_validates_recordings_in_rest_and_mcp() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        reference_only_deckpack_validates_recordings(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn reference_only_deckpack_validates_recordings(database_url: Option<String>) {
    use memoswish_core::assets::{AssetReference, AssetSpec, ObjectVersion};

    let (_, state, app, dir) = fixture(database_url, None).await;
    let owner = workspace(&state, "owner").await;
    let tenant = &owner.workspace.as_ref().unwrap().tenant_id;
    let bearer = &owner.access_token;
    let principal = state.services.auth.authenticate(Some(bearer)).await.unwrap();
    let api_token =
        state.services.auth.create_api_token(&principal, "Import", vec!["content:write".into()], None).await.unwrap();
    let deck = authored_deck(&app, bearer, "Existing attachment").await;
    let store = state.services.media.store();
    for (name, bytes, valid, managed, mcp) in [
        ("invalid", b"not audio".to_vec(), false, false, false),
        ("long", silent_mp3(600), false, false, false),
        ("valid", silent_mp3(8), true, false, false),
        ("tts-rest-invalid", b"not audio".to_vec(), false, true, false),
        ("tts-rest-valid", silent_mp3(8), true, true, false),
        ("tts-mcp-invalid", b"not audio".to_vec(), false, true, true),
        ("tts-mcp-valid", silent_mp3(8), true, true, true),
    ] {
        let mut asset = if managed {
            // 每个传输入口使用单独发布的对象，唯一的附件证据是独立 TTS 结果。
            let spec = AssetSpec {
                mime: "audio/mpeg".into(),
                size: bytes.len() as i64,
                sha256: memoswish_core::ids::sha256_hex(&bytes),
            };
            let intent = state.repo.prepare_asset(&principal, name, &spec, 3).await.unwrap();
            let claim = state.repo.claim_asset_job(tenant, "import-test", 30_000).await.unwrap().unwrap();
            assert_eq!(claim.job_id, intent.id);
            let attempt = state.repo.begin_upload(tenant, &claim, &store.namespace().unwrap()).await.unwrap();
            let receipt = store.put(&attempt.key, bytes, &spec.mime).await.unwrap();
            state.repo.record_upload(tenant, &attempt, &ObjectVersion::Unversioned).await.unwrap();
            let reference =
                AssetReference { asset_id: intent.asset_id, owner_id: name.into(), slot: "tts_result".into() };
            state.repo.publish_asset(&principal, &claim, &attempt.id, &reference).await.unwrap();
            assert!(state.repo.legacy_asset_cards(tenant, &receipt.key).await.unwrap().is_empty());
            receipt
        } else {
            let key = format!("tenants/{tenant}/fixtures/{name}.mp3");
            store.put(&key, bytes, "audio/mpeg").await.unwrap()
        };
        asset.url.clear();
        let mut card = source_card(&deck, "Existing", "Attachment");
        if !managed {
            // 先通过另一个媒体槽建立同租户的旧附件证据。
            card.visual.image = Some(asset.clone());
            state.repo.insert_card(tenant, &card).await.unwrap();
            card.visual.image = None;
        }
        card.front.title_lang = Some("en".into());
        card.front.title_pronunciation_audio = Some(Some(asset));
        let pack = json!({
            "version":"1.2", "deck":deck, "cards":[card], "exported_at":deck.created_at,
        });
        if !managed || !mcp {
            let (status, _, body) = send(&app, post_json("/study/v1/decks/import", &pack, Some(bearer))).await;
            let response: Value = serde_json::from_slice(&body).unwrap();
            if valid {
                assert_eq!(status, StatusCode::CREATED, "{name}: {response}");
                let imported = state.repo.list_cards(tenant, response["id"].as_str(), 10, 0).await.unwrap();
                assert_eq!(imported[0].front.title_pronunciation_audio, card.front.title_pronunciation_audio);
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {response}");
                assert_eq!(response["code"], "bad_request", "{name}: {response}");
            }
        }
        if !managed || mcp {
            let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"deck_import","arguments":{"pack":pack,"auto_tts":false},
            }});
            let mut request = post_json("/mcp", &call, Some(&api_token.plaintext));
            *request.uri_mut() = "/study/mcp".parse().unwrap();
            let (status, _, body) = send(&app, request).await;
            let response: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(status, StatusCode::OK, "{name}: {response}");
            assert_eq!(response["result"]["isError"], !valid, "{name}: {response}");
            if !valid {
                assert_eq!(
                    response["result"]["content"][0]["text"], "[bad_request] invalid input",
                    "{name}: {response}"
                );
            }
        }
    }
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

async fn operator(state: &AppState) -> memoswish_core::community::CommunityOperator {
    let session = account(state, "operator").await;
    let account = state.services.auth.authenticate_account(&session.access_token).await.unwrap();
    let pinned = [account.user_id.clone()];
    memoswish_core::community::CommunityOperator::from_pinned_session(account, &pinned).unwrap()
}

#[tokio::test]
async fn sqlite_community_fork_prepares_exact_visible_version_after_takedown() {
    community_fork_prepares_exact_visible_version(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_fork_prepares_exact_visible_version_after_takedown() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        community_fork_prepares_exact_visible_version(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn community_fork_prepares_exact_visible_version(database_url: Option<String>) {
    use memoswish_core::community::ModerationAction;

    let (_, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let updater = workspace(&state, "updater").await;
    let copier = workspace(&state, "copier").await;
    let operator = operator(&state).await;
    let bearer = &author.access_token;
    let tenant = &author.workspace.as_ref().unwrap().tenant_id;
    let updater_tenant = &updater.workspace.as_ref().unwrap().tenant_id;
    let copier_tenant = &copier.workspace.as_ref().unwrap().tenant_id;
    let (_, clip) = upload_clip(&app, bearer, "audio/mpeg", silent_mp3(8)).await;
    let clip: memoswish_protocol::AssetRef = serde_json::from_slice(&clip).unwrap();

    for recorded in [false, true] {
        let deck = authored_deck(&app, bearer, if recorded { "With recording" } else { "Without recording" }).await;
        let card = source_card(&deck, "Question", "Answer");
        state.repo.insert_card(tenant, &card).await.unwrap();
        let v1 = publish(&app, bearer, &deck, &[&card], None).await;
        let fork = fork_public_deck(&state, &app, updater_tenant, &updater.access_token, &v1).await;
        let mut draft = json!(card);
        draft["expected_revision"] = json!(card.revision);
        draft["front"]["title"] = json!("Revised question");
        if recorded {
            draft["front"]["title_lang"] = json!("en");
            draft["front"]["title_pronunciation_audio"] = json!(clip);
        }
        let (status, bytes) = save_recorded(&app, bearer, &draft).await;
        assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
        let card: Card = serde_json::from_slice(&bytes).unwrap();
        let v2 = publish(&app, bearer, &deck, &[&card], Some(&v1)).await;
        let v3 = publish(&app, bearer, &deck, &[&card], Some(&v2)).await;

        state
            .repo
            .moderate(
                &operator,
                &ModerationAction::TakeDown {
                    public_deck_id: v3.public_deck_id.clone(),
                    expected_version: v3.public_version,
                },
                "Version-specific test takedown",
            )
            .await
            .unwrap();
        let hidden = json!({"public_deck_id":v3.public_deck_id,"public_version":v3.public_version});
        let (status, _, _) =
            send(&app, post_json("/study/v1/community/forks", &hidden, Some(&copier.access_token))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let mut hidden_update = hidden;
        hidden_update["deck_id"] = json!(fork);
        let (status, _, _) =
            send(&app, post_json("/study/v1/community/fork-updates", &hidden_update, Some(&updater.access_token)))
                .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let copy = fork_public_deck(&state, &app, copier_tenant, &copier.access_token, &v2).await;
        let updated = apply(&app, &updater.access_token, &fork, &v2).await;
        assert_eq!(updated["public_version"], v2.public_version);
        assert_eq!(updated["updated"], 1);
        for (workspace, id) in [(copier_tenant, copy.as_str()), (updater_tenant, fork.as_str())] {
            let result = state.repo.list_cards(workspace, Some(id), 10, 0).await.unwrap().remove(0);
            assert_eq!(result.front.title, "Revised question");
            let recording = result.front.title_pronunciation_audio.flatten();
            assert_eq!(recording.as_ref().map(|asset| &asset.sha256), recorded.then_some(&clip.sha256));
            if let Some(recording) = recording {
                assert!(
                    state.services.media.store().read_legacy(&recording.key, recording.bytes).await.unwrap().is_some()
                );
            }
        }
    }
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn sqlite_late_recorded_card_report_compares_content() {
    late_recorded_card_report_compares_content(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_late_recorded_card_report_compares_content() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        late_recorded_card_report_compares_content(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

async fn late_recorded_card_report_compares_content(database_url: Option<String>) {
    let (_, state, app, dir) = fixture(database_url, None).await;
    let author = workspace(&state, "author").await;
    let reader = account(&state, "reader").await;
    let late_reader = account(&state, "late").await;
    let operator = operator(&state).await;
    let bearer = &author.access_token;
    let deck = authored_deck(&app, bearer, "Recorded deck").await;
    let (_, first) = upload_clip(&app, bearer, "audio/mpeg", silent_mp3(8)).await;
    let (_, second) = upload_clip(&app, bearer, "audio/mpeg", silent_mp3(9)).await;
    let mut draft = json!({"deck_id":deck.id,"front":{
        "title":"Question","title_lang":"en","title_pronunciation_audio":serde_json::from_slice::<Value>(&first).unwrap(),
    }});
    let (status, bytes) = save_recorded(&app, bearer, &draft).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
    let card: Card = serde_json::from_slice(&bytes).unwrap();
    let v1 = publish(&app, bearer, &deck, &[&card], None).await;
    let v2 = publish(&app, bearer, &deck, &[&card], Some(&v1)).await;
    let first = v1.snapshot.cards[0].front[0].pronunciation_audio().unwrap();
    let newer = v2.snapshot.cards[0].front[0].pronunciation_audio().unwrap();
    assert_eq!(first.sha256, newer.sha256);
    assert_ne!(first.url, newer.url);
    let mut report =
        json!({"public_deck_id":v1.public_deck_id,"public_version":1,"card_id":"card-1","reason":"unclear"});
    let path = "/study/v1/community/reports";
    let (status, _, _) = send(&app, post_json(path, &report, Some(&reader.access_token))).await;
    assert!(status.is_success(), "{status}");
    let reports = state.repo.reports(&operator, None, 10).await.unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].resolved_in_version, None);

    // 文本相同但录音摘要更新，已收与迟到的报告都应记录解决版次。
    draft["id"] = json!(card.id);
    draft["expected_revision"] = json!(card.revision);
    draft["front"]["title_pronunciation_audio"] = serde_json::from_slice(&second).unwrap();
    let (status, bytes) = save_recorded(&app, bearer, &draft).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&bytes));
    let edited: Card = serde_json::from_slice(&bytes).unwrap();
    let v3 = publish(&app, bearer, &deck, &[&edited], Some(&v2)).await;
    report["reason"] = json!("incorrect_content");
    let (status, _, _) = send(&app, post_json(path, &report, Some(&late_reader.access_token))).await;
    assert!(status.is_success(), "{status}");
    let reports = state.repo.reports(&operator, None, 10).await.unwrap();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|entry| entry.resolved_in_version == Some(v3.public_version)));
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn sqlite_server_pronunciation_caps_and_public_cache() {
    server_pronunciation_caps_and_public_cache(None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_server_pronunciation_caps_and_public_cache() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        server_pronunciation_caps_and_public_cache(Some(fixture.database_url())).await;
        fixture.cleanup().await;
    });
}

#[cfg(test)]
async fn server_pronunciation_caps_and_public_cache(database_url: Option<String>) {
    use base64::Engine as _;
    use memoswish_core::community::ModerationAction;
    use memoswish_core::ids::{new_id, sha256_hex};
    use memoswish_core::server_speech::{CharacterLimits, Speakable, SpeechCacheKey, SpeechCard, SpeechTarget};
    use memoswish_media::tts::elevenlabs::ElevenLabsConfig;
    use memoswish_protocol::{PrivacyPolicy, PrivacyUpdate, TtsTrack};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;

    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for CapturedLogs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = CapturedLogs::default();
    let sink = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter("memoswish=trace,reqwest=trace,hyper=trace,h2=trace")
            .with_writer(move || sink.clone())
            .finish(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Router::new().route(
        "/v1/text-to-speech/synthetic-voice/with-timestamps",
        axum::routing::post({
            let (calls, entered, release) = (calls.clone(), entered.clone(), release.clone());
            move |headers: axum::http::HeaderMap, axum::Json(payload): axum::Json<Value>| {
                let (calls, entered, release) = (calls.clone(), entered.clone(), release.clone());
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(headers["xi-api-key"], "SPEECH_TEST_SECRET");
                    assert!(payload.get("voice_settings").is_none());
                    assert!(matches!(payload["text"].as_str(), Some("Hello" | "World" | "No")));
                    if payload["text"] == "Hello" {
                        entered.notify_one();
                        release.notified().await;
                    }
                    if payload["text"] == "No" {
                        return (StatusCode::BAD_GATEWAY, axum::Json(json!({"message":"SPEECH_TEST_SECRET"})));
                    }
                    let audio = base64::engine::general_purpose::STANDARD.encode(vec![0; 4800]);
                    (StatusCode::OK, axum::Json(json!({"audio_base64":audio})))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let mock = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });

    let dir = std::env::temp_dir().join(new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let key_file = dir.join("speech-secret");
    std::fs::write(&key_file, "SPEECH_TEST_SECRET\n").unwrap();
    let mut cfg = Config {
        database_url,
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        community: crate::community::CommunityConfig { enabled: true, ..Default::default() },
        privacy: PrivacyPolicy {
            hosted: false,
            purpose_versions: [("external_tts".into(), "test-speech-v1".into())].into(),
            ..examples::sample_privacy_policy()
        },
        tts: crate::TtsConfig {
            elevenlabs: Some(ElevenLabsConfig {
                base_url,
                api_key_file: Some(key_file),
                voices: [("en".into(), "synthetic-voice".into())].into(),
                monthly_char_limit: 12,
                daily_account_char_limit: 7,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut state = AppState::build(cfg.clone()).await.unwrap();
    let author = workspace(&state, "speaker").await;
    let learner = workspace(&state, "listener").await;
    cfg.community.operator_user_ids = vec![author.account.user_id.clone()];
    state.config = Arc::new(cfg.clone());
    let moderator = operator(&state).await;
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(state.clone()));
    let token = &author.access_token;
    let other = &learner.access_token;
    let private_deck = authored_deck(&app, token, "Vocabulary").await;
    let other_deck = authored_deck(&app, other, "Other vocabulary").await;
    let make_card = |deck: &Deck, text: &str| {
        json!({"deck_id": deck.id,
        "front": {"title": text, "title_lang": "en-US"}, "back": {"title": "Answer"}})
    };
    let (status, body) = save_recorded(&app, token, &make_card(&private_deck, "Hello")).await;
    assert!(status.is_success());
    let hello: Card = serde_json::from_slice(&body).unwrap();
    let (status, body) = save_recorded(&app, token, &make_card(&private_deck, "No")).await;
    assert!(status.is_success());
    let failure: Card = serde_json::from_slice(&body).unwrap();
    let (status, body) = save_recorded(&app, token, &make_card(&private_deck, "World")).await;
    assert!(status.is_success());
    let world: Card = serde_json::from_slice(&body).unwrap();
    let (status, body) = save_recorded(&app, token, &make_card(&private_deck, "X")).await;
    assert!(status.is_success());
    let exceeded: Card = serde_json::from_slice(&body).unwrap();
    let (status, body) = save_recorded(&app, other, &make_card(&other_deck, "Mine")).await;
    assert!(status.is_success());
    let private: Card = serde_json::from_slice(&body).unwrap();
    let public = publish(&app, token, &private_deck, &[&hello, &world, &failure, &exceeded], None).await;
    let hash = |text: &str| sha256_hex(format!("en-US\0{text}").as_bytes());
    let block = hash("Hello");
    let workspace_path = |card: &Card, text: &str| {
        format!(concat!("/study", "/v1/cards/{}/pronunciation/{}/{}"), card.id, card.revision, hash(text))
    };
    let snapshot_path = |detail: &PublicDeckDetail, index: u32, text: &str| {
        format!(
            concat!("/study", "/v1/community/decks/{}/versions/{}/cards/{}/pronunciation/{}"),
            detail.public_deck_id,
            detail.public_version,
            index,
            hash(text),
        )
    };
    let public_path = snapshot_path(&public, 0, "Hello");
    let workspace_path_hello = workspace_path(&hello, "Hello");
    assert_eq!(send(&app, get(&public_path)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&app, post_json(&public_path, &json!({}), None)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, post_json(&public_path, &json!({}), Some(token))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    for session in [token, other] {
        let principal = state.services.auth.authenticate(Some(session)).await.unwrap();
        for (revision, (kind, version, value)) in [
            ("notice", cfg.privacy.notice_version.as_str(), ""),
            ("terms", cfg.privacy.terms_version.as_str(), ""),
            ("age", cfg.privacy.notice_version.as_str(), cfg.privacy.allowed_regions[0].as_str()),
            ("external_tts", cfg.privacy.purpose_versions["external_tts"].as_str(), ""),
        ]
        .into_iter()
        .enumerate()
        {
            state
                .repo
                .privacy_update(
                    &principal.tenant_id,
                    &principal,
                    &cfg.privacy,
                    &PrivacyUpdate {
                        expected_revision: revision as i64,
                        kind: kind.into(),
                        version: version.into(),
                        decision: true,
                        value: value.into(),
                    },
                )
                .await
                .unwrap();
        }
    }

    let wrong_block = format!("{}/{}", public_path.rsplit_once('/').unwrap().0, hash("Injected text"));
    assert_eq!(send(&app, post_json(&wrong_block, &json!({}), Some(token))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&app, post_json(&workspace_path_hello, &json!({}), Some(other))).await.0, StatusCode::NOT_FOUND);
    let reader = state.services.auth.authenticate(Some(other)).await.unwrap();
    let imported = export_and_import(&app, other, &other_deck.id).await;
    let imported_card = state.repo.list_cards(&reader.tenant_id, Some(&imported.id), 1, 0).await.unwrap().remove(0);
    assert_eq!(imported_card.front.title, private.front.title);
    assert_eq!(imported_card.front.title_lang, private.front.title_lang);
    let fork = fork_public_deck(&state, &app, &reader.tenant_id, other, &public).await;
    let copy = state
        .repo
        .list_cards(&reader.tenant_id, Some(&fork), 10, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|card| card.front.title == "Hello")
        .unwrap();
    let mut draft = serde_json::to_value(&copy).unwrap();
    draft["expected_revision"] = json!(copy.revision);
    draft["front"]["title"] = json!("Edit");
    let edited = state
        .repo
        .mutate_cards(
            &reader.tenant_id,
            &[CardMutation::Draft { id: copy.id, draft: serde_json::from_value(draft).unwrap() }],
        )
        .await
        .unwrap()
        .remove(0);
    assert_eq!(edited.front.title_lang.as_deref(), Some("en-US"));
    for path in [
        workspace_path(&private, &private.front.title),
        workspace_path(&imported_card, &imported_card.front.title),
        workspace_path(&edited, &edited.front.title),
    ] {
        assert_eq!(send(&app, post_json(&path, &json!({}), Some(other))).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    let ordinary_publication = publish(&app, other, &other_deck, &[&private], None).await;
    let ordinary_path = snapshot_path(&ordinary_publication, 0, &private.front.title);
    assert_eq!(send(&app, post_json(&ordinary_path, &json!({}), Some(other))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&app, post_json(&workspace_path_hello, &json!({}), Some(token))).await.0, StatusCode::NOT_FOUND);
    state
        .repo
        .moderate(
            &moderator,
            &ModerationAction::TakeDown {
                public_deck_id: public.public_deck_id.clone(),
                expected_version: public.public_version,
            },
            "Test snapshot takedown",
        )
        .await
        .unwrap();
    assert_eq!(send(&app, post_json(&public_path, &json!({}), Some(other))).await.0, StatusCode::NOT_FOUND);
    state
        .repo
        .moderate(
            &moderator,
            &ModerationAction::Restore {
                public_deck_id: public.public_deck_id.clone(),
                expected_version: public.public_version,
            },
            "Test snapshot restoration",
        )
        .await
        .unwrap();

    let engine = state.pronunciation.as_ref().unwrap();
    let info: Value = serde_json::from_slice(&send(&app, get("/study/v1/server-info")).await.2).unwrap();
    assert!(info["features"].as_array().unwrap().contains(&json!(format!(
        "{}{}",
        memoswish_core::server_speech::CONFIG_CAPABILITY_PREFIX,
        engine.configuration_identity(),
    ))));
    let mut stale = post_json(&public_path, &json!({}), Some(other));
    stale.headers_mut().insert(memoswish_core::server_speech::CONFIG_HEADER, "stale".parse().unwrap());
    assert_eq!(send(&app, stale).await.0, StatusCode::CONFLICT);

    state
        .repo
        .moderate(
            &moderator,
            &ModerationAction::BanAccount { user_id: reader.user_id.clone() },
            "Test account suspension",
        )
        .await
        .unwrap();
    for path in [&public_path, &workspace_path(&private, &private.front.title)] {
        assert_eq!(send(&app, post_json(path, &json!({}), Some(other))).await.0, StatusCode::FORBIDDEN);
    }
    let target = SpeechTarget {
        card: SpeechCard::Published { id: public.public_deck_id.clone(), version: public.public_version, index: 0 },
        block: block.clone(),
    };
    let source = Speakable { text: "Hello".into(), language: "en-US".into() };
    let digest = target.cache_key(Some(&reader), &engine.request_namespace(&source.language).unwrap(), &source);
    let key = SpeechCacheKey { target, source, digest };
    let admission = state
        .repo
        .begin_pronunciation(
            &reader,
            &key,
            &cfg.privacy,
            CharacterLimits { monthly: 12, per_account_daily: 7 },
            &cfg.community.operator_user_ids,
        )
        .await;
    assert!(matches!(admission, Err(memoswish_core::CoreError::Forbidden(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    state
        .repo
        .moderate(
            &moderator,
            &ModerationAction::LiftBan { user_id: reader.user_id.clone() },
            "Test account reinstatement",
        )
        .await
        .unwrap();

    let mut initial = {
        let (app, path, token) = (app.clone(), public_path.clone(), token.clone());
        tokio::spawn(async move { send(&app, post_json(&path, &json!({}), Some(&token))).await })
    };
    tokio::select! {
        ready = tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified()) => ready.unwrap(),
        outcome = &mut initial => {
            let (status, _, response) = outcome.unwrap();
            let captured = logs.0.lock().unwrap();
            let log = String::from_utf8_lossy(&captured);
            let storage = log.lines().filter(|line| line.contains("memoswish::server_pronunciation")).collect::<Vec<_>>();
            panic!("speech provider was not reached: {status} {}; {storage:?}", String::from_utf8_lossy(&response));
        }
    }
    assert_eq!(send(&app, post_json(&public_path, &json!({}), Some(other))).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(send(&app, get(&public_path)).await.0, StatusCode::NOT_FOUND);
    release.notify_one();
    let (status, _, result) = initial.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&result));
    let track: TtsTrack = serde_json::from_slice(&result).unwrap();
    let (status, _, guest) = send(&app, get(&public_path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(guest, result);
    let (status, _, cached) = send(&app, post_json(&public_path, &json!({}), Some(other))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cached, result);
    let public_audio = format!(
        concat!("/study", "/v1/community/decks/{}/versions/{}/cards/0/pronunciation/{}/{}"),
        public.public_deck_id, public.public_version, block, track.audio.key
    );
    let (status, headers, audio) = send(&app, get(&public_audio)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "audio/wav");
    assert_eq!(sha256_hex(&audio), track.audio.sha256);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let private_audio = format!(
        concat!("/study", "/v1/cards/{}/pronunciation/{}/{}/{}"),
        hello.id, hello.revision, block, track.audio.key,
    );
    assert_eq!(send(&app, get(&private_audio)).await.0, StatusCode::UNAUTHORIZED);
    for path in [&workspace_path_hello, &private_audio] {
        let request =
            Request::get(path).header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::NOT_FOUND);
    }

    let world_path = snapshot_path(&public, 1, "World");
    let (status, _, body) = send(&app, post_json(&world_path, &json!({}), Some(token))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "speech_daily_cap");
    let (status, _, body) = send(&app, post_json(&world_path, &json!({}), Some(other))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(serde_json::from_slice::<TtsTrack>(&body).unwrap().text, "World");
    assert_eq!(send(&app, post_json(&workspace_path_hello, &json!({}), Some(token))).await.0, StatusCode::NOT_FOUND);

    let failure_path = snapshot_path(&public, 2, "No");
    let (status, _, body) = send(&app, post_json(&failure_path, &json!({}), Some(token))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!String::from_utf8_lossy(&body).contains("SPEECH_TEST_SECRET"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    drop(app);
    drop(state);
    let reopened = AppState::build(cfg).await.unwrap();
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(reopened));
    assert_eq!(send(&app, post_json(&failure_path, &json!({}), Some(token))).await.0, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, body) = send(&app, post_json(&snapshot_path(&public, 3, "X"), &json!({}), Some(other))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "speech_monthly_cap");
    assert_eq!(send(&app, get(&public_path)).await.0, StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(!String::from_utf8_lossy(&logs.0.lock().unwrap()).contains("SPEECH_TEST_SECRET"));
    mock.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
