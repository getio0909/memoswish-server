//! 同一组真实会话在双库验证审批、可见性、复制和擦除边界。
use memoswish_core::{
    AccountPrincipal, CoreError, Principal, Role, community::*, lifecycle::DeleteWorkspace, repo::Repository,
};
use memoswish_protocol::*;

async fn session(repo: &impl Repository) -> (Principal, AccountPrincipal) {
    let (family, c) = crate::session_conformance::setup(repo).await;
    repo.session_issue(&family, &c, None).await.unwrap();
    let a = AccountPrincipal {
        session_id: Some(family.id),
        user_id: family.user_id.clone(),
        session_access_hash: Some(c.access_hash.clone()),
        generation: 0,
        legacy_issued_at: None,
    };
    let p = Principal {
        tenant_id: c.tenant_id.unwrap(),
        user_id: family.user_id,
        role: Role::Owner,
        scopes: None,
        via: "session".into(),
        session_access_hash: Some(c.access_hash),
        auth_generation: Some(0),
        membership_generation: Some(0),
        legacy_issued_at: None,
    };
    (p, a)
}
async fn suite(
    repo: &impl Repository,
    restore_stale: impl AsyncFn(&str, &CommunityFork, &str),
    legacy_snapshot: impl AsyncFn(&str, &str, PublicDeckSnapshot) -> SnapshotDigest,
) {
    let base = Some("https://example.com/study");
    let (author, account) = session(repo).await;
    let (learner, reader) = session(repo).await;
    let source = &author.tenant_id;
    let deck = examples::sample_deck();
    let mut card = examples::sample_card();
    card.front.blocks.push(ContentBlock::Link { url: "https://example.com/private".into(), title: None });
    card.front
        .blocks
        .push(ContentBlock::Image { asset: card.tts.as_ref().unwrap().audio.clone(), alt: "secret".into() });
    card.back.blocks.push(ContentBlock::text("/assets/tenants/secret"));
    card.attributes.insert("secret".into(), serde_json::json!("private metadata"));
    repo.insert_deck_with_cards(source, &deck, std::slice::from_ref(&card)).await.unwrap();
    let mut request: CommunityProposalRequest = serde_json::from_value(
        examples::all_fixtures().into_iter().find(|f| f.0 == "community-proposal-request").unwrap().1,
    )
    .unwrap();
    request.source_deck_id = deck.id;
    request.source_deck_revision = 1;
    request.cards = vec![CommunitySourceCard { card_id: card.id, revision: card.revision }];
    request.target = PublicationTarget::Publish {};
    assert!(repo.author_profile(source, &author).await.unwrap().author.is_none());
    let (editor_family, mut editor_credential) = crate::session_conformance::setup(repo).await;
    let generation = repo.membership_join(source, &editor_family.user_id, Role::Editor).await.unwrap();
    editor_credential.tenant_id = Some(source.clone());
    editor_credential.membership_generation = Some(generation);
    repo.session_issue(&editor_family, &editor_credential, None).await.unwrap();
    let editor = Principal {
        role: Role::Editor,
        user_id: editor_family.user_id,
        session_access_hash: Some(editor_credential.access_hash),
        membership_generation: Some(generation),
        ..author.clone()
    };
    assert!(matches!(
        repo.propose(source, &editor, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await,
        Err(CoreError::Forbidden(_))
    ));
    let p = repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
    assert!(p.omitted_items.iter().any(|s| s == "image"));
    let data = serde_json::to_string(&p.snapshot).unwrap();
    for private in ["secret", "private", "/assets/", "tenants/", &author.user_id, &author.tenant_id] {
        assert!(!data.contains(private));
    }
    let remembered = repo.author_profile(source, &author).await.unwrap().author.unwrap();
    assert_eq!(remembered, p.snapshot.attribution.author);
    let renamed = repo
        .set_author_profile(source, &author, &CommunityAuthorProfileUpdate { pseudonym: "New name".into() })
        .await
        .unwrap();
    assert_eq!(renamed.author.unwrap().public_author_id, remembered.public_author_id);
    let approval = |p: &CommunityProposalPreview| CommunityApproval {
        proposal_id: p.receipt.proposal_id.clone(),
        snapshot_digest: p.receipt.snapshot_digest.clone(),
        license: CommunityLicense::CcBySa40,
    };
    let legacy = repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
    let mut legacy_approval = approval(&legacy);
    let mut unsafe_snapshot = legacy.snapshot;
    unsafe_snapshot.cards[0].back = vec![PublicBlock::Quote { text: format!("From {}", editor.user_id), source: None }];
    legacy_approval.snapshot_digest = legacy_snapshot(source, &legacy_approval.proposal_id, unsafe_snapshot).await;
    assert!(matches!(repo.approve(source, &author, &legacy_approval, base).await, Err(CoreError::Invalid(_))));
    repo.reject(source, &author, &legacy_approval.proposal_id).await.unwrap();
    // 旧版可存入带凭据的来源；摘要正确也必须按当前部署的路由和工作区标识复查。
    let mut track = examples::sample_bgm_track();
    track.id = "bgm_abcdef0123456789".into();
    track.asset.url = "hTtPs://EXAMPLE.com/old-%6cocation".into();
    repo.save_bgm(Some(source), &track, None).await.unwrap();
    for reference in [
        "BGM_ABCDEF0123456789",
        "https://example.com/old-location",
        "https://example.com/path?%53ECRET=example",
        "https://example.com/path#access_token=example",
        "https://example.com/study/v1/auth/reset/request",
    ] {
        let legacy =
            repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
        let mut command = approval(&legacy);
        let mut snapshot = legacy.snapshot;
        snapshot.attribution.sources.push(format!("Source ({reference})"));
        command.snapshot_digest = legacy_snapshot(source, &command.proposal_id, snapshot).await;
        assert!(
            matches!(repo.approve(source, &author, &command, base).await, Err(CoreError::Invalid(message)) if message == PRIVATE_ATTRIBUTION_MESSAGE)
        );
        repo.reject(source, &author, &command.proposal_id).await.unwrap();
    }
    let q = approval(&p);
    let invalid = CommunityApproval { snapshot_digest: "a".repeat(64).try_into().unwrap(), ..q.clone() };
    assert!(repo.approve(source, &author, &invalid, base).await.is_err());
    assert!(repo.approve(&learner.tenant_id, &learner, &q, base).await.is_err());
    let disposable =
        repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
    repo.reject(source, &author, &disposable.receipt.proposal_id).await.unwrap();
    assert!(repo.approve(source, &author, &approval(&disposable), base).await.is_err());
    let mut delegated = author.clone();
    delegated.via = "api_token".into();
    assert!(repo.approve(source, &delegated, &q, base).await.is_err());
    assert!(repo.proposal(&reader, &q.proposal_id).await.unwrap().is_none());
    assert_eq!(repo.proposal(&account, &q.proposal_id).await.unwrap().unwrap(), p);
    assert_eq!(repo.pending(source, &author).await.unwrap(), vec![p]);
    let (first, replay) =
        tokio::join!(repo.approve(source, &author, &q, base), repo.approve(source, &author, &q, base));
    let first = first.unwrap();
    assert_eq!(first, replay.unwrap());
    let id = &first.public_deck_id;
    assert_eq!(first.snapshot.attribution.author, remembered);
    let filters = PublicCatalogQuery {
        language: Some(request.language.clone()),
        tag: Some(request.tags[0].clone()),
        difficulty: request.difficulty.clone(),
        cursor: None,
        limit: Some(1),
    };
    assert_eq!(repo.list(&reader, &filters).await.unwrap().items[0].public_deck_id, *id);
    assert!(
        repo.list(&reader, &PublicCatalogQuery { tag: Some("absent".into()), ..filters })
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let follow = CommunitySubscription { public_deck_id: id.clone(), subscribed: true };
    repo.subscribe(&reader, &follow).await.unwrap();
    let list = CommunityListQuery { cursor: None, limit: None };
    assert!(!repo.subscriptions(&reader, &list).await.unwrap().items[0].has_new_version);
    assert!(!repo.preferences(&reader).await.unwrap().only_own_knowledge);
    repo.set_preferences(&reader, &AccountFeedPreferenceUpdate { only_own_knowledge: true }).await.unwrap();
    assert!(repo.preferences(&reader).await.unwrap().only_own_knowledge);
    assert!(!repo.preferences(&account).await.unwrap().only_own_knowledge);
    let cmd = CommunityFork { public_deck_id: id.clone(), public_version: 1 };
    let period = chrono::Utc::now().format("%Y-%m").to_string();
    let authority = memoswish_core::imports::ImportAuthority::capture(&learner, None);
    let work = crate::import_conformance::owned_work(&learner, 0);
    let held = work.cards.len() as i64;
    let import = repo.accept_import(&authority, "pending", &"a".repeat(64), &work, Some(held), 1).await.unwrap();
    assert_eq!(repo.held_import_usage(&learner.tenant_id, &period).await.unwrap(), held);
    assert!(matches!(
        repo.fork(&learner.tenant_id, &learner, &cmd, Some(held), None).await,
        Err(CoreError::QuotaExceeded(_))
    ));
    assert!(repo.list_decks(&learner.tenant_id).await.unwrap().is_empty());
    assert!(repo.list_cards(&learner.tenant_id, None, 10, 0).await.unwrap().is_empty());
    assert_eq!(repo.detail(CatalogViewer::Anonymous, id, None).await.unwrap().unwrap().added_by_count, 0);
    assert_eq!(repo.get_usage(&learner.tenant_id, "card_writes", &period).await.unwrap(), 0);
    let claim = repo.claim_import(&learner.tenant_id, &import.id, 30_000).await.unwrap().unwrap();
    repo.fail_import(&learner.tenant_id, &claim).await.unwrap();
    let (one, two) = tokio::join!(
        repo.fork(&learner.tenant_id, &learner, &cmd, Some(1), None),
        repo.fork(&learner.tenant_id, &learner, &cmd, Some(1), None)
    );
    let copy = one.unwrap();
    assert_eq!(copy, two.unwrap());
    assert_eq!(repo.get_usage(&learner.tenant_id, "card_writes", &period).await.unwrap(), 1);
    assert!(repo.delete_deck(&learner.tenant_id, &copy.deck_id).await.unwrap());
    restore_stale(&learner.tenant_id, &cmd, &copy.deck_id).await;
    let replacement = repo.fork(&learner.tenant_id, &learner, &cmd, Some(2), None).await.unwrap();
    assert_ne!(replacement.deck_id, copy.deck_id);
    assert_eq!(repo.list_cards(&learner.tenant_id, Some(&replacement.deck_id), 10, 0).await.unwrap().len(), 1);
    assert_eq!(repo.get_usage(&learner.tenant_id, "card_writes", &period).await.unwrap(), 2);
    assert_eq!(repo.detail(CatalogViewer::Anonymous, id, None).await.unwrap().unwrap().added_by_count, 1);
    let copy = replacement;
    request.target = PublicationTarget::Update { public_deck_id: id.clone(), expected_version: 1 };
    request.pseudonym = "New name".into();
    let q1 =
        approval(&repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap());
    let q2 =
        approval(&repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap());
    let second = repo.approve(source, &author, &q1, base).await.unwrap();
    assert_eq!((second.public_version, second.added_by_count), (2, 1));
    let operator =
        CommunityOperator::from_pinned_session(reader.clone(), std::slice::from_ref(&reader.user_id)).unwrap();
    let report = CommunityReport { public_deck_id: id.clone(), public_version: 1, reason: "spam".into() };
    repo.report(&reader, &report).await.unwrap();
    repo.report(&account, &report).await.unwrap();
    repo.report(&reader, &CommunityReport { public_version: 2, ..report.clone() }).await.unwrap();
    let reports = repo.reports(&operator, None, 50).await.unwrap();
    assert_eq!(reports.len(), 3);
    assert!(reports.iter().all(|r| r.publisher_user_id.as_ref() == Some(&author.user_id)));
    repo.moderate(
        &operator,
        &ModerationAction::TakeDown { public_deck_id: id.clone(), expected_version: 1 },
        "review old version",
    )
    .await
    .unwrap();
    assert!(repo.detail(CatalogViewer::Anonymous, id, Some(1)).await.unwrap().is_none());
    assert_eq!(repo.detail(CatalogViewer::Anonymous, id, None).await.unwrap().unwrap().public_version, 2);
    assert!(repo.fork(&learner.tenant_id, &learner, &cmd, None, None).await.is_err());
    repo.moderate(&operator, &ModerationAction::Restore { public_deck_id: id.clone(), expected_version: 1 }, "appeal")
        .await
        .unwrap();
    assert!(repo.detail(CatalogViewer::Anonymous, id, Some(1)).await.unwrap().is_some());
    assert!(matches!(repo.approve(source, &author, &q2, base).await, Err(CoreError::Conflict(_))));
    repo.subscribe(&reader, &follow).await.unwrap();
    assert!(repo.subscriptions(&reader, &list).await.unwrap().items[0].has_new_version);
    repo.fork(&learner.tenant_id, &learner, &CommunityFork { public_version: 2, ..cmd.clone() }, None, None)
        .await
        .unwrap();
    assert!(!repo.subscriptions(&reader, &list).await.unwrap().items[0].has_new_version);
    assert_eq!(repo.detail(CatalogViewer::Anonymous, id, None).await.unwrap().unwrap().added_by_count, 1);
    assert!(
        repo.unpublish(source, &author, &CommunityUnpublish { public_deck_id: id.clone(), expected_version: 1 })
            .await
            .is_err()
    );
    repo.unpublish(source, &author, &CommunityUnpublish { public_deck_id: id.clone(), expected_version: 2 })
        .await
        .unwrap();
    assert!(repo.detail(CatalogViewer::Anonymous, id, Some(1)).await.unwrap().is_none());
    assert!(repo.fork(&learner.tenant_id, &learner, &cmd, Some(1), None).await.is_err());
    assert!(repo.subscriptions(&reader, &list).await.unwrap().items.is_empty());
    request.target = PublicationTarget::Publish {};
    let q =
        approval(&repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap());
    let other = repo.approve(source, &author, &q, base).await.unwrap();
    for deck_id in [id, &other.public_deck_id] {
        repo.hide(&reader, &CommunityHide { public_deck_id: deck_id.clone(), hidden: true }).await.unwrap();
    }
    let page_query = CommunityListQuery { cursor: None, limit: Some(1) };
    let first_page = repo.hidden_decks(&reader, &page_query).await.unwrap();
    let next = CommunityListQuery { cursor: Some(first_page.next_cursor.unwrap()), limit: Some(1) };
    let second_page = repo.hidden_decks(&reader, &next).await.unwrap();
    assert_ne!(first_page.public_deck_ids, second_page.public_deck_ids);
    assert!(second_page.next_cursor.is_none());
    assert!(repo.hidden_decks(&account, &next).await.is_err());
    assert!(repo.blocked_authors(&reader, &next).await.is_err());
    assert!(repo.hidden_decks(&account, &page_query).await.unwrap().public_deck_ids.is_empty());
    assert!(
        repo.detail(CatalogViewer::Account { user_id: &account.user_id }, &other.public_deck_id, None)
            .await
            .unwrap()
            .is_some()
    );
    repo.hide(&reader, &CommunityHide { public_deck_id: other.public_deck_id.clone(), hidden: false }).await.unwrap();
    let pending =
        approval(&repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap());
    for action in [
        ModerationAction::BanPublication { user_id: author.user_id.clone() },
        ModerationAction::BanAccount { user_id: author.user_id.clone() },
    ] {
        repo.moderate(&operator, &action, "review author").await.unwrap();
        assert!(repo.detail(CatalogViewer::Anonymous, &other.public_deck_id, None).await.unwrap().is_none());
        assert!(repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.is_err());
        assert!(repo.approve(source, &author, &pending, base).await.is_err());
        assert!(
            repo.fork(
                &learner.tenant_id,
                &learner,
                &CommunityFork { public_deck_id: other.public_deck_id.clone(), public_version: 1 },
                None,
                None,
            )
            .await
            .is_err()
        );
    }
    repo.moderate(&operator, &ModerationAction::LiftBan { user_id: author.user_id.clone() }, "appeal").await.unwrap();
    assert!(repo.approve(source, &author, &pending, base).await.is_err());
    assert!(repo.detail(CatalogViewer::Anonymous, &other.public_deck_id, None).await.unwrap().is_some());
    let old =
        approval(&repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap());
    let renamed = DeckEdit {
        expected_revision: request.source_deck_revision,
        title: "Revised source".into(),
        description: "Revision check".into(),
        language: "en".into(),
    };
    repo.edit_deck(source, &author, &request.source_deck_id, &renamed).await.unwrap();
    assert!(matches!(repo.approve(source, &author, &old, base).await, Err(CoreError::Conflict(_))));
    repo.delete_workspace(&author, &DeleteWorkspace { confirmed_tenant_id: source.clone() }).await.unwrap();
    assert!(repo.detail(CatalogViewer::Anonymous, &other.public_deck_id, None).await.unwrap().is_none());
    // 在另一个有共同所有者的工作区销户，作品撤展而工作区继续存在。
    let (coowner, _) = session(repo).await;
    repo.membership_join(&learner.tenant_id, &coowner.user_id, Role::Owner).await.unwrap();
    let copied = repo.list_cards(&learner.tenant_id, Some(&copy.deck_id), 10, 0).await.unwrap();
    let mut reissue = request.clone();
    reissue.source_deck_id = copy.deck_id.clone();
    reissue.cards = vec![CommunitySourceCard { card_id: copied[0].id.clone(), revision: 1 }];
    let remixed = repo
        .propose(&learner.tenant_id, &learner, &reissue, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES)
        .await
        .unwrap();
    assert!(remixed.snapshot.attribution.credits.contains(&remembered.public_author_id));
    let incomplete = repo
        .propose(&learner.tenant_id, &learner, &reissue, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES)
        .await
        .unwrap();
    let mut incomplete_approval = approval(&incomplete);
    let mut incomplete_snapshot = incomplete.snapshot;
    incomplete_snapshot.attribution.modification_note.clear();
    incomplete_approval.snapshot_digest =
        legacy_snapshot(&learner.tenant_id, &incomplete_approval.proposal_id, incomplete_snapshot).await;
    assert!(matches!(
        repo.approve(&learner.tenant_id, &learner, &incomplete_approval, base).await,
        Err(CoreError::Conflict(_))
    ));
    let remixed = repo.approve(&learner.tenant_id, &learner, &approval(&remixed), base).await.unwrap();
    repo.close_account_authorized(
        &memoswish_core::lifecycle::AccountAuthority::Workspace(learner.clone()),
        &memoswish_core::lifecycle::CloseAccount { confirmed_exclusive_workspaces: vec![] },
    )
    .await
    .unwrap();
    assert!(repo.detail(CatalogViewer::Anonymous, &remixed.public_deck_id, None).await.unwrap().is_none());
    let private = repo.list_cards(&learner.tenant_id, Some(&copy.deck_id), 10, 0).await.unwrap();
    assert_eq!(private.len(), 1);
    assert_eq!(private[0].attributes["community_attribution"]["author"]["pseudonym"], remembered.pseudonym);
}

// 旧版删除卡组后留下的映射；唯一约束同时验证新版删除已清理原行。
macro_rules! run_suite {
    ($repo:expr) => {{
        let repo = $repo;
        suite(&repo, async |tenant, command, deck| {
            sqlx::query("INSERT INTO community_forks(tenant_id,public_deck_id,public_version,deck_id,attribution_json) VALUES($1,$2,$3,$4,'{}')")
                .bind(tenant).bind(&command.public_deck_id).bind(i64::from(command.public_version)).bind(deck)
                .execute(repo.pool()).await.unwrap();
        }, async |tenant, id, snapshot| {
            // 模拟旧代码封存的提案，使摘要与旧快照一致。
            let raw: String = sqlx::query_scalar("SELECT canonical_json FROM community_proposals WHERE tenant_id=$1 AND proposal_id=$2")
                .bind(tenant).bind(id).fetch_one(repo.pool()).await.unwrap();
            let mut canonical: serde_json::Value = serde_json::from_str(&raw).unwrap();
            canonical["snapshot"] = serde_json::json!(snapshot);
            canonical.sort_all_objects();
            let raw = canonical.to_string();
            let digest = memoswish_core::ids::sha256_hex(raw.as_bytes());
            sqlx::query("UPDATE community_proposals SET canonical_json=$3,snapshot_digest=$4 WHERE tenant_id=$1 AND proposal_id=$2")
                .bind(tenant).bind(id).bind(raw).bind(&digest).execute(repo.pool()).await.unwrap();
            digest.try_into().unwrap()
        }).await
    }};
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_community_transactions() {
    run_suite!(crate::sqlite::SqliteRepository::in_memory().await.unwrap());
}
#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_transactions() {
    crate::pg_test_support::run_pg_test(|owner| async move {
        let url = crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").expect("PostgreSQL URL required");
        let fixture = owner.fixture(&url).await;
        run_suite!(fixture.repository(4).await.unwrap());
        fixture.cleanup().await;
    });
}
