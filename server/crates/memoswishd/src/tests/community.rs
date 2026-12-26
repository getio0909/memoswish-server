//! 子路径路由与限流使用生产组装，访客不留下学习数据。
use super::*;

#[cfg(test)]
#[tokio::test]
async fn community_guest_reads_under_mount_without_issuing_learning_events() {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let cfg = Config {
        data_dir: dir.clone(),
        community: crate::community::CommunityConfig {
            enabled: true,
            seed_starters: true,
            public_base_url: Some("https://example.com/study".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let state = AppState::build(cfg.clone()).await.unwrap();
    let pool = sqlx::SqlitePool::connect(&cfg.database_url()).await.unwrap();
    let counts = || async {
        let row:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT COUNT(*) FROM feedback_events),(SELECT COUNT(*) FROM feed_sessions),(SELECT COUNT(*) FROM memory_states)").fetch_one(&pool).await.unwrap();
        row
    };
    let before = counts().await;
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(state.clone()));
    let (status, headers, html) = send(&app, get("/study/c/starter-grid-walk")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let html = String::from_utf8(html).unwrap();
    for part in ["向东", "CC BY-SA 4.0", "在 App 中打开", "%2Fstudy"] {
        assert!(html.contains(part));
    }
    assert!(!html.contains("<script"));
    assert_eq!(send(&app, get("/study/v1/community/decks")).await.0, StatusCode::UNAUTHORIZED);
    let search = "/v1/community/decks?q=%E5%90%91%E4%B8%9C&limit=1";
    let search = format!("/study{search}");
    let (status, headers, wire) = send(&app, get(&search)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let results: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(results["items"][0]["public_deck_id"], "starter-grid-walk");
    assert!(results["items"][0]["search_match"]["matching_card_count"].as_u64().unwrap() > 0);
    assert_eq!(send(&app, get("/study/v1/community/decks?q=")).await.0, StatusCode::BAD_REQUEST);
    let mut bad_credentials = get(&search);
    bad_credentials.headers_mut().insert(header::AUTHORIZATION, "Bearer bad".parse().unwrap());
    assert_eq!(send(&app, bad_credentials).await.0, StatusCode::UNAUTHORIZED);
    let feed = "/study/v1/community/feed?limit=1";
    let (status, _, wire) = send(&app, get(feed)).await;
    assert_eq!(status, StatusCode::OK);
    let page: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0].get("delivery_id"), Some(&Value::Null));
    let next = format!("{feed}&cursor={}", page["next_cursor"].as_str().unwrap());
    let next: Value = serde_json::from_slice(&send(&app, get(&next)).await.2).unwrap();
    assert_ne!(next["items"], page["items"]);
    let mut limited = false;
    for _ in 0..80 {
        if send(&app, get(feed)).await.0 == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
    }
    assert!(limited);
    let (status, headers, _) = send(&app, get(&search)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert_eq!(before, counts().await);
    pool.close().await;
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn community_browser_approval_requires_original_workspace_session_and_digest() {
    publication_and_fork(None, None).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires MEMOSWISH_TEST_POSTGRES_URL and psql"]
fn postgres_community_publication_and_fork() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        let independent = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        publication_and_fork(Some(fixture.database_url()), Some(independent.database_url())).await;
        independent.cleanup().await;
        fixture.cleanup().await;
    });
}

#[cfg(test)]
async fn publication_and_fork(database_url: Option<String>, independent_url: Option<String>) {
    use memoswish_protocol::{ContentBlock, ContentMetadata, ContentProvenance, RegisterRequest, examples};
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let cfg = Config {
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        resource_policy: memoswish_auth::quota::ResourceLimits {
            monthly_card_writes: Some(2000),
            ..Default::default()
        },
        registration_open: true,
        database_url,
        seed_demo: false,

        community: crate::community::CommunityConfig {
            enabled: true,
            seed_starters: false,
            public_base_url: Some("https://example.com/study".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let state = AppState::build(cfg).await.unwrap();
    let account = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "author@example.com".into(),
            password: "a sample phrase 123".into(),
            display_name: "张三".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let memberships = state.services.auth.session_memberships(&account.access_token).await.unwrap();
    let tenant = &memberships[0].tenant_id;
    let workspace = state.services.auth.select_session_workspace(&account.access_token, tenant).await.unwrap();
    let member = state
        .services
        .auth
        .register_session(&RegisterRequest {
            email: "member@example.com".into(),
            password: "another sample phrase 123".into(),
            display_name: "Unlisted contributor".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    let member_id = &member.account.user_id;
    state.repo.membership_join(tenant, member_id, memoswish_core::Role::Editor).await.unwrap();
    let deck = examples::sample_deck();
    let mut card = examples::sample_card();
    let mut media = card.clone();
    media.id = memoswish_core::ids::new_id();
    let download = "https://example.com/opaque-download";
    media.tts.as_mut().unwrap().audio.url = "HtTpS://EXAMPLE.com/%6Fpaque-download".into();
    let mut track = examples::sample_bgm_track();
    track.id = "bgm_a1b2c3d4e5f60789".into();
    state.repo.save_bgm(Some(tenant), &track, None).await.unwrap();
    let private_references = [
        "BGM_%611B2C3D4E5F60789",
        "legacy-recording",
        "BIN%61RYKEY",
        "Study-Deck-Archive",
        "card-from-archive",
        "https://example.com/other?view=one#%4EoNcE=fragment-value",
        "https://example.com/other?X-AmZ-Date=signed-value",
        "https://example.com/study/v1/auth/oidc/sample/start?attempt=one&launch=launch-value",
        "https://EXAMPLE.com/study/v1/auth/reset/private-reset",
    ];
    track.id = "LEGACY-recording".into();
    track.asset.key = "BinaryKey".into();
    state.repo.save_bgm(Some(tenant), &track, None).await.unwrap();
    for reference in private_references {
        card.front.blocks.push(ContentBlock::text(format!("Reference ({reference})")));
    }
    card.front.blocks.push(ContentBlock::text(download));
    card.front.blocks.push(ContentBlock::Quote {
        text: format!("Private contributor {member_id}"),
        source: None,
        lang: None,
        pronunciation_audio: None,
    });
    let sentence = "这组卡片由张三整理，署名为「张三」。";
    card.back.blocks.push(ContentBlock::text(sentence));
    let later_download = "https://example.com/second-attachment";
    card.back.blocks.push(ContentBlock::text(later_download));
    let ordinary_text = "Lesson 17: mathematics, 0 and CC-BY-SA-4.0";
    card.front.blocks.push(ContentBlock::text(ordinary_text));
    let public_text =
        "Example A8b3X9c2Q7e4R5t6Y1u2I3o4P5a6S7d8F9g0H1j2K3M and https://example.com/study/c/starter-grid-walk";
    card.front.blocks.push(ContentBlock::text(public_text));
    let rights_a = format!("Licensed original lesson {}", "a".repeat(9 * 1024));
    let rights_b = format!("Independent grant {}", "b".repeat(9 * 1024));
    let private_source = format!("sha256:{}", memoswish_core::ids::sha256_hex(b"source identity"));
    let provenance = ContentProvenance {
        method: "import".into(),
        attribution: "Original illustrator".into(),
        sources: vec!["https://example.com/lesson".into()],
        rights: rights_a.clone(),
        source_id: Some(private_source.clone()),
        source_id_is_digest: true,
        ..Default::default()
    };
    card.content = Some(ContentMetadata {
        provenance: provenance.clone(),
        observed_generation: None,
        publication: "published".into(),
    });
    media.content = card.content.clone();
    media.content.as_mut().unwrap().provenance.rights = rights_b.clone();
    state.repo.insert_deck_with_cards(tenant, &deck, &[card.clone(), media.clone()]).await.unwrap();
    let principal = state.services.auth.authenticate(Some(&workspace.access_token)).await.unwrap();
    let preset = "bgm_calm_pad";
    let assignment = serde_json::from_value(json!({"track_id":preset})).unwrap();
    card = state.services.assign_bgm(&principal, None, vec![card.id.clone()], &assignment).await.unwrap().remove(0);
    assert_eq!(card.bgm.as_ref().unwrap().track.id, preset);
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(state.clone()));
    // 通过实际导出与导入路由写入普通位置码，再发布同工作区的另一个卡组。
    let mut ordinary = examples::sample_deck();
    ordinary.id = "study-deck-archive".into();
    let ordinary_cards: Vec<_> = (0..22)
        .map(|index| {
            let mut c = examples::sample_card();
            c.id = if index == 0 { "Card-From-Archive".into() } else { memoswish_core::ids::new_id() };
            c.deck_id = ordinary.id.clone();
            c.tts = None;
            c.bgm = None;
            c
        })
        .collect();
    state.repo.insert_deck_with_cards(tenant, &ordinary, &ordinary_cards).await.unwrap();
    let imported = export_and_import(&app, &workspace.access_token, &ordinary.id).await;
    let imported_cards = state.repo.list_cards(tenant, Some(&imported.id), 100, 0).await.unwrap();
    assert_eq!(imported_cards.len(), 22);
    assert!(imported_cards.iter().all(|c| !c.attributes.contains_key("community_origin")));
    assert!(imported_cards.iter().any(|c| c.content.as_ref().unwrap().provenance.source_id.as_deref() == Some("0")));
    let request = json!({"source_deck_id":deck.id,"source_deck_revision":1,"cards":[{"card_id":card.id,"revision":card.revision},{"card_id":media.id,"revision":media.revision}],
        "target":{"action":"publish"},"title":"<script>test</script>","description":"Preview","tags":[],"language":"en",
        "bgm_preset_id":preset,"pseudonym":"Paper","credits":"Paper","sources":["Original lesson"],"rights_statement":"Original writing","modification_note":"First edition"});
    for unsafe_credit in [
        ContentProvenance { attribution: "Contributor <person@example.com>".into(), ..provenance.clone() },
        ContentProvenance { sources: vec![download.into()], ..provenance.clone() },
        ContentProvenance {
            sources: vec!["https://example.com/object?X-Amz-Signature=private".into()],
            ..provenance.clone()
        },
        ContentProvenance { rights: format!("Recorded by {}", account.account.user_id), ..provenance.clone() },
        ContentProvenance {
            attribution: format!("Contributor record {}", memoswish_core::ids::new_id()),
            ..provenance.clone()
        },
        ContentProvenance { attribution: format!("Via {private_source}"), ..provenance.clone() },
        ContentProvenance { attribution: format!("Access {}", workspace.access_token), ..provenance.clone() },
    ]
    .into_iter()
    .chain(
        private_references
            .map(|reference| ContentProvenance { attribution: format!("Credit ({reference})"), ..provenance.clone() }),
    ) {
        let mut imported = card.clone();
        imported.id = memoswish_core::ids::new_id();
        imported.content.as_mut().unwrap().provenance = unsafe_credit;
        imported.bgm = media.bgm.clone();
        state.repo.insert_card(tenant, &imported).await.unwrap();
        let mut unsafe_request = request.clone();
        unsafe_request["cards"][0] = json!({"card_id":imported.id,"revision":imported.revision});
        let (status, _, bytes) =
            send(&app, post_json("/study/v1/community/proposals", &unsafe_request, Some(&workspace.access_token)))
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8(bytes).unwrap().contains("required public attribution contains private information"));
    }
    let proposals = "/study/v1/community/proposals";
    let bearer = Some(workspace.access_token.as_str());
    let mut unsafe_title = request.clone();
    unsafe_title["tags"] = json!([member_id]);
    assert_eq!(send(&app, post_json(proposals, &unsafe_title, bearer)).await.0, StatusCode::BAD_REQUEST);

    let (status, _, pending) = send(&app, post_json(proposals, &request, bearer)).await;
    assert_eq!(status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&pending));
    let pending: Value = serde_json::from_slice(&pending).unwrap();
    assert!(
        pending["snapshot"]["cards"][0]["back"].as_array().unwrap().contains(&json!({"type":"text","text":sentence}))
    );
    assert!(pending["snapshot"].to_string().contains(later_download));
    assert!(!pending["snapshot"].to_string().contains(member_id));
    for reference in private_references {
        assert!(!pending["snapshot"].to_string().contains(reference));
    }
    let mut unselected = media.clone();
    unselected.id = memoswish_core::ids::new_id();
    unselected.tts.as_mut().unwrap().audio.url = "hTtPs://EXAMPLE.COM/%73econd-attachment".into();
    let label = |value: &str| ContentProvenance { source_id: Some(value.into()), ..Default::default() };
    unselected.tts.as_mut().unwrap().provenance = Some(label("CC-BY-SA-4.0"));
    unselected.bgm.as_mut().unwrap().track.provenance = Some(label("mathematics"));
    unselected.content.as_mut().unwrap().provenance.source_id = Some("17".into());
    unselected.content.as_mut().unwrap().provenance.source_id_is_digest = false;
    state.repo.insert_card(tenant, &unselected).await.unwrap();
    let stale = json!({"proposal_id":pending["receipt"]["proposal_id"],"snapshot_digest":pending["receipt"]["snapshot_digest"],"license":"CC-BY-SA-4.0"});
    assert_eq!(send(&app, post_json("/study/v1/community/approvals", &stale, bearer)).await.0, StatusCode::BAD_REQUEST);
    let (status, _, bytes) = send(&app, post_json(proposals, &request, bearer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let proposal: Value = serde_json::from_slice(&bytes).unwrap();
    let receipt = &proposal["receipt"];
    let confirm = url::Url::parse(receipt["confirmation_url"].as_str().unwrap()).unwrap();
    let (status, _, page) = send(&app, get(confirm.path())).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8(page).unwrap();
    assert!(!page.contains("Original writing"));
    assert!(page.contains("卡片文字将按原文公开"));
    let detail = format!("/study/v1/community/proposals/{}", receipt["proposal_id"].as_str().unwrap());
    assert_eq!(send(&app, get(&detail)).await.0, StatusCode::UNAUTHORIZED);
    let owned = Request::get(&detail)
        .header(header::AUTHORIZATION, format!("Bearer {}", account.access_token))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, owned).await.0, StatusCode::OK);
    let approve = "/study/v1/community/approvals";
    let consent = json!({"proposal_id":receipt["proposal_id"],"license":"CC-BY-SA-4.0","snapshot_digest":receipt["snapshot_digest"]});
    assert_eq!(send(&app, post_json(approve, &consent, Some(&account.access_token))).await.0, StatusCode::UNAUTHORIZED);
    let mut replaced = consent.clone();
    replaced["snapshot"] = json!({});
    assert_eq!(
        send(&app, post_json(approve, &replaced, Some(&workspace.access_token))).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, _, published) = send(&app, post_json(approve, &consent, Some(&workspace.access_token))).await;
    assert_eq!(status, StatusCode::OK);
    let d: Value = serde_json::from_slice(&published).unwrap();
    let attribution = &d["snapshot"]["attribution"];
    assert_eq!(attribution["license"], "CC-BY-SA-4.0");
    assert_eq!(attribution["author"]["pseudonym"], "Paper");
    assert_ne!(attribution["author"]["public_author_id"], account.account.user_id);
    assert!(!attribution.to_string().contains("张三"));
    assert!(d["snapshot"]["cards"][0]["back"].as_array().unwrap().contains(&json!({"type":"text","text":sentence})));
    let path = format!("/study/c/{}", d["public_deck_id"].as_str().unwrap());
    let html = String::from_utf8(send(&app, get(&path)).await.2).unwrap();
    assert!(html.contains("&lt;script&gt;test&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    let (status, _, feed) = send(&app, get("/study/v1/community/feed")).await;
    assert_eq!(status, StatusCode::OK);
    let anonymous: Value = serde_json::from_slice(&feed).unwrap();
    assert_eq!(anonymous["items"][0]["snapshot"]["bgm_preset_id"], preset);
    for public in [&html, &String::from_utf8(feed).unwrap()] {
        for visible in [
            sentence,
            ordinary_text,
            public_text,
            "Original illustrator",
            "https://example.com/lesson",
            "Licensed original lesson",
        ] {
            assert!(public.contains(visible));
        }
        for private in [
            member_id.as_str(),
            "Unlisted contributor",
            later_download,
            download,
            "person@example.com",
            private_source.as_str(),
            &account.account.user_id,
            tenant,
            &media.id,
        ]
        .into_iter()
        .chain(private_references)
        {
            assert!(!public.contains(private));
        }
    }

    // 换掉唯一正在使用该预设的卡片，后续更新仍能选取只在历史修订出现的公开标识。
    let other = serde_json::from_value(json!({"track_id":"bgm_focus_pad"})).unwrap();
    let changed = state.services.assign_bgm(&principal, None, vec![card.id.clone()], &other).await.unwrap().remove(0);
    let mut update = request.clone();
    update["cards"][0]["revision"] = json!(changed.revision);
    update["target"] = json!({"action":"update","public_deck_id":d["public_deck_id"],"expected_version":1});
    update["modification_note"] = json!("First edition\nRevised wording");
    // 跨过单字符数字的位置，验证再导入后的包内编号不会误伤许可证版本。
    for _ in 0..20 {
        let mut extra = media.clone();
        extra.id = memoswish_core::ids::new_id();
        state.repo.insert_card(tenant, &extra).await.unwrap();
        update["cards"].as_array_mut().unwrap().push(json!({"card_id":extra.id,"revision":extra.revision}));
    }
    let (status, _, bytes) = send(&app, post_json(proposals, &update, bearer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let receipt = serde_json::from_slice::<Value>(&bytes).unwrap()["receipt"].clone();
    let consent = json!({"proposal_id":receipt["proposal_id"],"snapshot_digest":receipt["snapshot_digest"],"license":"CC-BY-SA-4.0"});
    let (status, _, bytes) = send(&app, post_json(approve, &consent, bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let source: memoswish_protocol::PublicDeckDetail = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(source.public_version, 2);
    let rights = &source.snapshot.attribution.rights_statement;
    assert!(rights.len() > 16 * 1024 && rights.contains(&rights_a) && rights.contains(&rights_b));
    let member_workspaces = state.services.auth.session_memberships(&member.access_token).await.unwrap();
    let destination = member_workspaces.iter().find(|m| &m.tenant_id != tenant).unwrap();
    let editor =
        state.services.auth.select_session_workspace(&member.access_token, &destination.tenant_id).await.unwrap();
    let fork_id = fork_public_deck(&state, &app, &destination.tenant_id, &editor.access_token, &source).await;
    let copied = state.repo.list_cards(&destination.tenant_id, Some(&fork_id), 100, 0).await.unwrap();
    // 按首张公开卡的独有正文定位，不能用数据库返回的随机卡片 ID 排序。
    let first = copied.iter().find(|c| c.back.blocks.contains(&ContentBlock::text(sentence))).unwrap();
    assert!(state.repo.delete_card(&destination.tenant_id, &first.id).await.unwrap());
    let original_attribution = fork_attribution(&source);
    let expected = json!({"origin":{"public_deck_id":source.public_deck_id,"public_version":source.public_version},
        "attribution":original_attribution});
    let pack = export_pack(&app, &editor.access_token, &fork_id, "portable").await;
    assert_eq!(pack["content"]["community_notice"], expected);
    assert_eq!(pack["content"]["cards"].as_array().unwrap().len(), copied.len() - 1);
    let mut old_pack = pack.clone();
    old_pack["content"].as_object_mut().unwrap().remove("community_notice");
    let work = state.services.content.prepare_portable_deck_pack(&principal, &old_pack).unwrap();
    let old_import = import_pack(&app, &editor.access_token, &old_pack).await;
    assert_eq!(export_pack(&app, &editor.access_token, &old_import.id, "").await["community_notice"], expected);
    let imported = import_pack(&app, &editor.access_token, &pack).await;
    let cards = state.repo.list_cards(&destination.tenant_id, Some(&imported.id), 100, 0).await.unwrap();
    assert_eq!(cards.len(), copied.len() - 1);
    let legacy = export_pack(&app, &editor.access_token, &imported.id, "").await;
    assert_eq!(legacy["community_notice"], expected);
    let legacy_carriers: Vec<_> =
        cards.iter().filter(|c| c.attributes["community_attribution"] == expected["attribution"]).collect();
    assert_eq!(legacy_carriers.len(), 1);
    assert!(state.repo.delete_card(&destination.tenant_id, &legacy_carriers[0].id).await.unwrap());
    let reference = cards.iter().find(|card| card.attributes["community_attribution"].is_string()).unwrap();
    let digest = memoswish_core::ids::sha256_hex(&serde_json::to_vec(&original_attribution).unwrap());
    assert_eq!(reference.attributes["community_attribution"], digest);
    let adaptation =
        republish(&app, &editor.access_token, &imported, std::slice::from_ref(reference), &source, false).await;
    let adapted_fork = fork_public_deck(&state, &app, tenant, &workspace.access_token, &adaptation).await;
    let adapted_pack = export_pack(&app, &workspace.access_token, &adapted_fork, "portable").await;
    independent_upgrade(independent_url, &work, &pack, &source, &adapted_pack, &adaptation).await;

    let mut unsafe_attribution = json!(source.snapshot.attribution);
    unsafe_attribution["modification_note"] = json!(format!("Edited by {member_id}"));
    for invalid in [unsafe_attribution, json!("0".repeat(64))] {
        let mut altered = reference.clone();
        altered.id = memoswish_core::ids::new_id();
        altered.attributes.insert("community_attribution".into(), invalid);
        state.repo.insert_card(&destination.tenant_id, &altered).await.unwrap();
        let mut candidate = request.clone();
        candidate["source_deck_id"] = json!(imported.id);
        candidate["cards"] = json!([{"card_id":altered.id,"revision":altered.revision}]);
        let (status, _, error) = send(&app, post_json(proposals, &candidate, Some(&editor.access_token))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!String::from_utf8(error).unwrap().contains(member_id));
    }

    for card in state.repo.list_cards(&destination.tenant_id, Some(&imported.id), 100, 0).await.unwrap() {
        assert!(state.repo.delete_card(&destination.tenant_id, &card.id).await.unwrap());
    }
    let empty = export_pack(&app, &editor.access_token, &imported.id, "portable").await;
    assert_eq!(empty["content"]["cards"], json!([]));
    assert_eq!(empty["content"]["community_notice"], expected);
    state.repo.seed_community().await.unwrap();
    for starter in ["starter-paper-folds", "starter-grid-walk"] {
        starter_round_trip(&state, &app, tenant, &workspace.access_token, starter).await;
    }
    {
        let limit = state.services.quota.card_write_limit(tenant).await.unwrap().unwrap();
        let period = memoswish_auth::quota::current_period();
        let used = state.repo.get_usage(tenant, "card_writes", &period).await.unwrap();
        state.repo.add_usage(tenant, "card_writes", &period, limit - used).await.unwrap();
        let fork = json!({"public_deck_id":d["public_deck_id"], "public_version":1});
        let response = send(&app, post_json("/study/v1/community/forks", &fork, Some(&workspace.access_token))).await;
        assert_eq!(response.0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(state.repo.get_usage(tenant, "card_writes", &period).await.unwrap(), limit);
    }
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

// 以旧导入事务使用的列写入真实便携包的归一化结果，随后让实例启动迁移。
macro_rules! import_before_notice {
    ($pool:expr, $migrations:literal, $work:expr, $tenant:expr) => {{
        let pool = $pool;
        let full = sqlx::migrate!($migrations);
        let before = sqlx::migrate::Migrator {
            migrations: full.iter().filter(|m| m.version < 41).cloned().collect::<Vec<_>>().into(),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        before.run(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let deck = &$work.deck;
        sqlx::query("INSERT INTO tenants(id,name,created_at) VALUES($1,'Legacy workspace',$2)")
            .bind($tenant).bind(deck.created_at).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO decks(id,tenant_id,title,description,language,tags,created_at) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(&deck.id).bind($tenant).bind(&deck.title).bind(&deck.description).bind(&deck.language)
            .bind(sqlx::types::Json(&deck.tags)).bind(deck.created_at).execute(&mut *tx).await.unwrap();
        for card in &$work.cards {
            sqlx::query("INSERT INTO cards(id,tenant_id,deck_id,template,revision,body,created_at,updated_at) VALUES($1,$2,$3,$4,1,$5,$6,$7)")
                .bind(&card.id).bind($tenant).bind(&deck.id).bind(&card.template).bind(sqlx::types::Json(card))
                .bind(card.created_at).bind(card.updated_at).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        pool.close().await;
    }};
}

#[cfg(test)]
async fn independent_upgrade(
    database_url: Option<String>,
    legacy: &memoswish_core::imports::ImportWork,
    pack: &Value,
    source: &memoswish_protocol::PublicDeckDetail,
    adapted_pack: &Value,
    adaptation: &memoswish_protocol::PublicDeckDetail,
) {
    use memoswish_core::community::CatalogViewer;
    let tenant = "upgraded-workspace";
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    std::fs::create_dir(&dir).unwrap();
    let cfg = Config {
        data_dir: dir.clone(),
        database_url,
        mode: DeploymentMode::MultiTenant,
        registration_open: true,
        seed_demo: false,
        community: crate::community::CommunityConfig {
            enabled: true,
            public_base_url: Some("https://mirror.example.com/study".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let url = cfg.database_url();
    if url.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect_with(
            url.parse::<sqlx::sqlite::SqliteConnectOptions>().unwrap().create_if_missing(true),
        )
        .await
        .unwrap();
        import_before_notice!(pool, "../memoswish-storage/migrations/sqlite", legacy, tenant);
    } else {
        #[cfg(feature = "postgres")]
        {
            let pool = sqlx::PgPool::connect(&url).await.unwrap();
            import_before_notice!(pool, "../memoswish-storage/migrations/postgres", legacy, tenant);
        }
    }
    let state = AppState::build(cfg).await.unwrap();
    assert!(state.repo.detail(CatalogViewer::Anonymous, &source.public_deck_id, None).await.unwrap().is_none());
    let account = state
        .services
        .auth
        .register_session(&memoswish_protocol::RegisterRequest {
            email: "remixer@example.com".into(),
            password: "another sample phrase 123".into(),
            display_name: "Remixer".into(),
            consent: None,
            tenant_name: None,
        })
        .await
        .unwrap();
    state.repo.membership_join(tenant, &account.account.user_id, memoswish_core::Role::Owner).await.unwrap();
    let session = state.services.auth.select_session_workspace(&account.access_token, tenant).await.unwrap();
    let app = Router::new().nest("/study", crate::auth_defenses::test_router(state.clone()));
    let bearer = &session.access_token;
    let direct = import_pack(&app, bearer, pack).await;
    let reexport = export_pack(&app, bearer, &direct.id, "").await;
    assert_eq!(reexport["community_notice"], pack["content"]["community_notice"]);
    assert_eq!(reexport["community_notice"]["attribution"], json!(fork_attribution(source)));
    let selected = state.repo.list_cards(tenant, Some(&direct.id), 1, 0).await.unwrap();
    let approved = republish(&app, bearer, &direct, &selected, source, true).await;
    let public = state.repo.detail(CatalogViewer::Anonymous, &approved.public_deck_id, None).await.unwrap().unwrap();
    assert_eq!(public.snapshot, approved.snapshot);

    // 普通提案正文即使使用源作者 UUID 也须经本地目录核对。外站豁免只用于随包继承的署名。
    let mut request = adaptation_request(&direct, &selected);
    request["title"] = json!(source.snapshot.attribution.author.public_author_id);
    assert_eq!(
        send(&app, post_json("/study/v1/community/proposals", &request, Some(bearer))).await.0,
        StatusCode::BAD_REQUEST
    );

    let carriers: Vec<_> = legacy.cards.iter().filter(|c| c.attributes["community_attribution"].is_object()).collect();
    assert_eq!(carriers.len(), 1);
    assert!(legacy.cards.iter().any(|c| c.attributes["community_attribution"].is_string()));
    assert!(state.repo.delete_card(tenant, &carriers[0].id).await.unwrap());
    let expected = &pack["content"]["community_notice"];
    assert_eq!(export_pack(&app, bearer, &legacy.deck.id, "").await["community_notice"], *expected);
    let recovered = export_pack(&app, bearer, &legacy.deck.id, "portable").await;
    assert_eq!(recovered["content"]["community_notice"], *expected);
    let imported = import_pack(&app, bearer, &recovered).await;
    let cards = state.repo.list_cards(tenant, Some(&imported.id), 1, 0).await.unwrap();
    let approved = republish(&app, bearer, &imported, &cards, source, true).await;
    let public = state.repo.detail(CatalogViewer::Anonymous, &approved.public_deck_id, None).await.unwrap().unwrap();
    assert_eq!(public.snapshot, approved.snapshot);
    let adapted = import_pack(&app, bearer, adapted_pack).await;
    let selected = state.repo.list_cards(tenant, Some(&adapted.id), 1, 0).await.unwrap();
    let next = republish(&app, bearer, &adapted, &selected, adaptation, true).await;
    assert!(next.snapshot.attribution.credits.contains(&source.snapshot.attribution.author.public_author_id));
    let mut single = pack.clone();
    single["content"]["deck"]["card_count"] = json!(1);
    single["content"]["cards"].as_array_mut().unwrap().truncate(1);
    single["content"]["cards"][0]["attributes"] = json!({});
    for (field, bad) in [
        ("/origin/public_deck_id", "invalid-origin"),
        ("/attribution/author/public_author_id", "invalid-author"),
        ("/attribution/author/public_author_id", account.account.user_id.as_str()),
        ("/attribution/modification_note", bearer.as_str()),
        ("/origin/public_deck_id", approved.public_deck_id.as_str()),
    ] {
        let mut altered = single.clone();
        *altered["content"]["community_notice"].pointer_mut(field).unwrap() = json!(bad);
        let deck = import_pack(&app, bearer, &altered).await;
        let cards = state.repo.list_cards(tenant, Some(&deck.id), 1, 0).await.unwrap();
        let request = adaptation_request(&deck, &cards);
        let (status, _, body) = send(&app, post_json("/study/v1/community/proposals", &request, Some(bearer))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!String::from_utf8(body).unwrap().contains(bad));
    }
    drop(app);
    crate::runtime::cleanup_test_app(dir, &[&state]).await;
}

async fn starter_round_trip(state: &AppState, app: &Router, tenant: &str, bearer: &str, id: &str) {
    use memoswish_core::community::CatalogViewer;
    use memoswish_protocol::PublicBlock;
    let detail = state.repo.detail(CatalogViewer::Anonymous, id, Some(1)).await.unwrap().unwrap();
    let public = &detail.snapshot;
    let (imported, cards) = portable_round_trip(state, app, tenant, bearer, &detail).await;
    let command = json!({"public_deck_id":id,"public_version":1});
    let attribution = fork_attribution(&detail);
    for expected in &public.cards {
        let [PublicBlock::Text { text: title, .. }] = expected.front.as_slice() else {
            panic!("expected starter question")
        };
        let [PublicBlock::Text { text: answer, .. }] = expected.back.as_slice() else {
            panic!("expected starter answer")
        };
        let card = cards.iter().find(|card| &card.front.title == title).unwrap();
        assert_eq!(&card.back.title, answer);
        assert_eq!(card.attributes["community_attribution"], json!(attribution));
        assert_eq!(card.attributes["community_origin"], command);
        let provenance = &card.content.as_ref().unwrap().provenance;
        assert_eq!(provenance.attribution, public.attribution.credits);
        assert!(provenance.rights.contains(&public.attribution.rights_statement));
    }
    republish(app, bearer, &imported, &cards, &detail, false).await;
}

async fn portable_round_trip(
    state: &AppState,
    app: &Router,
    tenant: &str,
    bearer: &str,
    source: &memoswish_protocol::PublicDeckDetail,
) -> (Deck, Vec<Card>) {
    let public = &source.snapshot;
    let fork_id = fork_public_deck(state, app, tenant, bearer, source).await;
    let imported = export_and_import(app, bearer, &fork_id).await;
    assert_ne!(imported.id, fork_id);
    assert_eq!(imported.title, public.title);
    assert_eq!(imported.language, public.language);
    let cards = state.repo.list_cards(tenant, Some(&imported.id), 100, 0).await.unwrap();
    assert_eq!(cards.len(), public.cards.len());
    (imported, cards)
}

fn fork_attribution(source: &memoswish_protocol::PublicDeckDetail) -> memoswish_protocol::PublicAttribution {
    assert!(source.snapshot.attribution.source_url.is_none());
    memoswish_protocol::PublicAttribution {
        source_url: Some(format!("https://example.com/study/c/{}", source.public_deck_id)),
        ..source.snapshot.attribution.clone()
    }
}

async fn fork_public_deck(
    state: &AppState,
    app: &Router,
    tenant: &str,
    bearer: &str,
    source: &memoswish_protocol::PublicDeckDetail,
) -> String {
    let public = &source.snapshot;
    let command = json!({"public_deck_id":source.public_deck_id,"public_version":source.public_version});
    let period = memoswish_auth::quota::current_period();
    let used = state.repo.get_usage(tenant, "card_writes", &period).await.unwrap();
    let (status, _, receipt) = send(app, post_json("/study/v1/community/forks", &command, Some(bearer))).await;
    assert_eq!(status, StatusCode::OK);
    let fork: memoswish_protocol::CommunityForkReceipt = serde_json::from_slice(&receipt).unwrap();
    assert_eq!(state.repo.get_usage(tenant, "card_writes", &period).await.unwrap(), used + public.cards.len() as i64);
    fork.deck_id
}

async fn export_and_import(app: &Router, bearer: &str, deck_id: &str) -> Deck {
    let pack = export_pack(app, bearer, deck_id, "portable").await;
    import_pack(app, bearer, &pack).await
}

async fn export_pack(app: &Router, bearer: &str, deck_id: &str, kind: &str) -> Value {
    let path = format!("/study/v1/decks/{deck_id}/export");
    let path = if kind.is_empty() { path } else { format!("{path}/{kind}") };
    let export =
        Request::get(path).header(header::AUTHORIZATION, format!("Bearer {bearer}")).body(Body::empty()).unwrap();
    let (status, _, bytes) = send(app, export).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

async fn import_pack(app: &Router, bearer: &str, pack: &Value) -> Deck {
    let (status, _, deck) = send(app, post_json("/study/v1/decks/import/portable", pack, Some(bearer))).await;
    assert_eq!(status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&deck));
    serde_json::from_slice(&deck).unwrap()
}

fn adaptation_request(imported: &Deck, cards: &[Card]) -> Value {
    let selected: Vec<_> = cards.iter().map(|c| json!({"card_id":c.id,"revision":c.revision})).collect();
    json!({"source_deck_id":imported.id,"source_deck_revision":imported.revision,
        "cards":selected,"target":{"action":"publish"},"title":"Adaptation","description":"","tags":[],
        "language":"en","pseudonym":"Remixer","credits":"New credits","sources":["New lesson"],
        "rights_statement":"New grant","modification_note":"Edited after import"})
}

async fn republish(
    app: &Router,
    bearer: &str,
    imported: &Deck,
    cards: &[Card],
    source: &memoswish_protocol::PublicDeckDetail,
    external: bool,
) -> memoswish_protocol::PublicDeckDetail {
    let request = adaptation_request(imported, cards);
    let (status, _, bytes) = send(app, post_json("/study/v1/community/proposals", &request, Some(bearer))).await;
    assert_eq!(status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&bytes));
    let pending: Value = serde_json::from_slice(&bytes).unwrap();
    let approve = json!({"proposal_id":pending["receipt"]["proposal_id"],"snapshot_digest":pending["receipt"]["snapshot_digest"],"license":"CC-BY-SA-4.0"});
    let (status, _, bytes) = send(app, post_json("/study/v1/community/approvals", &approve, Some(bearer))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let result: memoswish_protocol::PublicDeckDetail = serde_json::from_slice(&bytes).unwrap();
    assert_ne!(source.public_deck_id, result.public_deck_id);
    let previous = &source.snapshot.attribution;
    let next = &result.snapshot.attribution;
    assert_eq!(next.author.pseudonym, "Remixer");
    assert_ne!(next.author.public_author_id, previous.author.public_author_id);
    for credit in [&previous.author.pseudonym, &previous.author.public_author_id, &previous.credits] {
        assert!(next.credits.contains(credit));
    }
    assert_eq!(next.license, previous.license);
    assert!(next.rights_statement.contains(&previous.rights_statement));
    let citation = format!("{} v{}", source.public_deck_id, source.public_version);
    let citation =
        if external { format!("External origin: {citation} ({})", previous.author.public_author_id) } else { citation };
    assert!(next.sources.contains(&citation));
    assert!(previous.sources.iter().all(|s| next.sources.contains(s)));
    assert_eq!(next.modification_note, format!("{}\nEdited after import", previous.modification_note));
    result
}

#[tokio::test]
async fn community_rest_boundaries_require_first_party_credentials_except_guest_feed() {
    let dir = std::env::temp_dir().join(memoswish_core::ids::new_id());
    let cfg = Config {
        data_dir: dir.clone(),
        mode: DeploymentMode::MultiTenant,
        community: crate::community::CommunityConfig { enabled: true, seed_starters: true, ..Default::default() },
        ..Default::default()
    };
    let state = AppState::build(cfg).await.unwrap();
    let app = crate::auth_defenses::test_router(state.clone());
    for (method, path, expected) in [
        ("DELETE", "/v1/community/proposals/absent-proposal", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/author-profile", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/decks", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/decks/starter-grid-walk", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/feed", StatusCode::OK),
        ("GET", "/v1/community/fork-diff", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/fork-overlap", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/forks/starter-grid-walk?deck_id=sample-copy", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/proposals", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/published", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/proposals/absent-proposal", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/subscriptions", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/me/feed-preferences", StatusCode::UNAUTHORIZED),
        ("PATCH", "/v1/community/author-profile", StatusCode::UNAUTHORIZED),
        ("PATCH", "/v1/me/feed-preferences", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/approvals", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/fork-updates", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/forks", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/proposals", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/unpublish", StatusCode::UNAUTHORIZED),
        ("POST", "/v1/community/reports", StatusCode::UNAUTHORIZED),
        ("PUT", "/v1/community/hidden-deck", StatusCode::UNAUTHORIZED),
        ("PUT", "/v1/community/blocked-author", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/hidden-decks", StatusCode::UNAUTHORIZED),
        ("GET", "/v1/community/blocked-authors", StatusCode::UNAUTHORIZED),
        ("PUT", "/v1/community/subscription", StatusCode::UNAUTHORIZED),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let (status, headers, body) = send(&app, request).await;
        assert_eq!(status, expected, "{method} {path}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let payload: Value = serde_json::from_slice(&body).unwrap();
        if expected == StatusCode::OK {
            assert_eq!(payload["items"][0].get("delivery_id"), Some(&Value::Null));
        } else {
            assert!(payload["code"].is_string());
        }
    }
    drop(app);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

mod fork_updates;
