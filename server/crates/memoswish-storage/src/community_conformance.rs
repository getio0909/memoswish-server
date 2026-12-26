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
fn proposal_request() -> CommunityProposalRequest {
    serde_json::from_value(
        examples::all_fixtures().into_iter().find(|f| f.0 == "community-proposal-request").unwrap().1,
    )
    .unwrap()
}

fn approval(p: &CommunityProposalPreview) -> CommunityApproval {
    CommunityApproval {
        proposal_id: p.receipt.proposal_id.clone(),
        snapshot_digest: p.receipt.snapshot_digest.clone(),
        license: CommunityLicense::CcBySa40,
    }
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
    card.tags.extend(["cmd:find".into(), "unselected-tag".into(), "/assets/tenants/secret".into()]);
    repo.insert_deck_with_cards(source, &deck, std::slice::from_ref(&card)).await.unwrap();
    let mut request = proposal_request();
    request.source_deck_id = deck.id;
    request.source_deck_revision = 1;
    request.cards = vec![CommunitySourceCard { card_id: card.id, revision: card.revision, public_tags: vec![] }];
    request.target = PublicationTarget::Publish {};
    for invalid_tag in ["absent", "/assets/tenants/secret"] {
        request.cards[0].public_tags = vec![invalid_tag.into()];
        assert!(matches!(
            repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await,
            Err(CoreError::Invalid(_))
        ));
    }
    request.cards[0].public_tags = vec!["cmd:find".into()];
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
    assert!(p.snapshot.cards[0].back.contains(&PublicBlock::Text {
        text: "cmd:find".into(),
        lang: None,
        title_lang: None,
        pronunciation_audio: None
    }));
    let search = PublicCatalogQuery { q: Some("find".into()), ..Default::default() };
    assert!(repo.search(CatalogViewer::Anonymous, &search).await.unwrap().items.is_empty());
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
    let legacy = repo.propose(source, &author, &request, base, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
    let mut legacy_approval = approval(&legacy);
    let mut unsafe_snapshot = legacy.snapshot;
    unsafe_snapshot.cards[0].back = vec![PublicBlock::Quote {
        text: format!("From {}", editor.user_id),
        source: None,
        lang: None,
        pronunciation_audio: None,
    }];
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
    let found = repo.search(CatalogViewer::Anonymous, &search).await.unwrap().items;
    assert_eq!(found[0].public_deck_id, *id);
    assert_eq!(found[0].search_match.as_ref().unwrap().matching_card_count, 1);
    for private in ["unselected-tag", "private metadata", "secret"] {
        let query = PublicCatalogQuery { q: Some(private.into()), ..Default::default() };
        assert!(repo.search(CatalogViewer::Anonymous, &query).await.unwrap().items.is_empty());
    }
    assert_eq!(first.snapshot.attribution.author, remembered);
    let filters = PublicCatalogQuery {
        sort: None,
        q: None,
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
    let published = repo.published(source, &author).await.unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(
        (&published[0].source_deck_id, &published[0].public_deck_id, published[0].public_version),
        (&request.source_deck_id, id, 2)
    );
    assert_eq!((&published[0].title, published[0].added_by_count), (&second.snapshot.title, 1));
    assert_eq!(published[0].card_count as usize, second.snapshot.cards.len());
    assert!(repo.published(&learner.tenant_id, &learner).await.unwrap().is_empty());
    let operator =
        CommunityOperator::from_pinned_session(reader.clone(), std::slice::from_ref(&reader.user_id)).unwrap();
    let report = CommunityReport {
        public_deck_id: id.clone(),
        public_version: 1,
        reason: "spam".into(),
        card_id: None,
        note: None,
    };
    repo.report(&reader, &report).await.unwrap();
    repo.report(&account, &report).await.unwrap();
    repo.report(&reader, &CommunityReport { public_version: 2, ..report.clone() }).await.unwrap();
    let reports = repo.reports(&operator, None, 50).await.unwrap();
    assert_eq!(reports.len(), 3);
    assert!(reports.iter().all(|r| r.publisher_user_id.as_ref() == Some(&author.user_id)));
    // 当前版本被下架后别人已看不到，不再列为已公开。
    repo.moderate(
        &operator,
        &ModerationAction::TakeDown { public_deck_id: id.clone(), expected_version: 2 },
        "review current version",
    )
    .await
    .unwrap();
    assert!(repo.published(source, &author).await.unwrap().is_empty());
    repo.moderate(&operator, &ModerationAction::Restore { public_deck_id: id.clone(), expected_version: 2 }, "appeal")
        .await
        .unwrap();
    assert_eq!(repo.published(source, &author).await.unwrap().len(), 1);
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
    assert!(repo.published(source, &author).await.unwrap().is_empty());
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
    reissue.cards = vec![CommunitySourceCard { card_id: copied[0].id.clone(), revision: 1, public_tags: vec![] }];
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

    projected_card_limit(repo, legacy_snapshot).await;
}

async fn projected_card_limit(
    repo: &impl Repository,
    legacy_snapshot: impl AsyncFn(&str, &str, PublicDeckSnapshot) -> SnapshotDigest,
) {
    use memoswish_core::{
        content::CardMutation,
        content_validation::{MAX_BLOCKS_PER_FACE, validate_card},
    };

    let (author, _) = session(repo).await;
    let (learner, _) = session(repo).await;
    let source = &author.tenant_id;
    let deck = examples::sample_deck();
    let mut card = examples::sample_card();
    card.front.title = "Quill boundary exercise".into();
    card.back = CardFace {
        title: String::new(),
        title_lang: None,
        title_pronunciation_audio: None,
        subtitle: None,
        blocks: vec![
            ContentBlock::Code {
                language: "shell".into(),
                source: "printf example".into(),
                highlight_lines: vec![],
            };
            MAX_BLOCKS_PER_FACE
        ],
    };
    let tag = "cmd:quill";
    card.tags.push(tag.into());
    validate_card(&card).unwrap();
    repo.insert_deck_with_cards(source, &deck, std::slice::from_ref(&card)).await.unwrap();

    let mut request = proposal_request();
    request.source_deck_id = deck.id;
    request.source_deck_revision = 1;
    request.target = PublicationTarget::Publish {};
    request.cards =
        vec![CommunitySourceCard { card_id: card.id.clone(), revision: card.revision, public_tags: vec![tag.into()] }];
    let propose = async |q: &CommunityProposalRequest| {
        repo.propose(source, &author, q, None, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await
    };
    let search = PublicCatalogQuery { q: Some("quill".into()), ..Default::default() };
    let viewer = CatalogViewer::Anonymous;
    let error = format!("card {}: projected back exceeds {MAX_BLOCKS_PER_FACE} content blocks", card.id);
    assert!(matches!(propose(&request).await, Err(CoreError::Invalid(message)) if message == error));
    assert!(repo.pending(source, &author).await.unwrap().is_empty());
    assert!(repo.search(viewer, &search).await.unwrap().items.is_empty());

    request.cards[0].public_tags.clear();
    let preview = propose(&request).await.unwrap();
    let mut old_approval = approval(&preview);
    let mut old_snapshot = preview.snapshot;
    old_snapshot.cards[0].back.push(PublicBlock::Text {
        text: tag.into(),
        lang: None,
        title_lang: None,
        pronunciation_audio: None,
    });
    old_approval.snapshot_digest = legacy_snapshot(source, &old_approval.proposal_id, old_snapshot).await;
    assert!(matches!(repo.approve(source, &author, &old_approval, None).await,
        Err(CoreError::Invalid(message)) if message == error));
    repo.reject(source, &author, &old_approval.proposal_id).await.unwrap();
    assert!(repo.search(viewer, &search).await.unwrap().items.is_empty());

    let preview = propose(&request).await.unwrap();
    let first = repo.approve(source, &author, &approval(&preview), None).await.unwrap();
    let found = repo.search(viewer, &search).await.unwrap().items;
    let [result] = found.as_slice() else { panic!("expected one boundary search result") };
    assert_eq!((&result.public_deck_id, result.public_version), (&first.public_deck_id, 1));
    let fork = CommunityFork { public_deck_id: result.public_deck_id.clone(), public_version: result.public_version };
    let copy = repo.fork(&learner.tenant_id, &learner, &fork, None, None).await.unwrap();
    let copied = repo.list_cards(&learner.tenant_id, Some(&copy.deck_id), 10, 0).await.unwrap().remove(0);
    assert_eq!(copied.back.blocks.len(), MAX_BLOCKS_PER_FACE);

    // 让出一个块后公开标签，并核对原卡 ID 上确实写入了新版标签。
    card.back.blocks.pop();
    let draft = CardDraft {
        id: Some(card.id.clone()),
        expected_revision: Some(card.revision),
        deck_id: request.source_deck_id.clone(),
        template: None,
        language: None,
        front: card.front,
        back: card.back,
        tags: card.tags,
        attributes: Default::default(),
        ducking: None,
        visual: None,
    };
    let revised = repo.mutate_cards(source, &[CardMutation::Draft { id: card.id, draft }]).await.unwrap().remove(0);
    request.cards[0].revision = revised.revision;
    request.cards[0].public_tags.push(tag.into());
    request.target = PublicationTarget::Update { public_deck_id: first.public_deck_id, expected_version: 1 };
    let preview = propose(&request).await.unwrap();
    let second = repo.approve(source, &author, &approval(&preview), None).await.unwrap();
    let found = repo.search(viewer, &search).await.unwrap().items;
    let [result] = found.as_slice() else { panic!("expected one updated boundary search result") };
    assert_eq!((&result.public_deck_id, result.public_version), (&second.public_deck_id, 2));
    let update = CommunityForkUpdate {
        deck_id: copy.deck_id,
        public_deck_id: result.public_deck_id.clone(),
        public_version: result.public_version,
        preview_token: None,
    };
    let receipt = repo.update_fork(&learner.tenant_id, &learner, &update, None, None).await.unwrap();
    assert_eq!((receipt.updated, receipt.added, receipt.archived, receipt.kept_local), (1, 0, 0, 0));
    let updated = repo.get_card(&learner.tenant_id, &copied.id).await.unwrap().unwrap();
    assert_eq!(updated.back.blocks.len(), MAX_BLOCKS_PER_FACE);
    assert_eq!(updated.back.blocks.last(), Some(&ContentBlock::text(tag)));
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

macro_rules! run_search_suite {
    ($pool:expr, $migrations:literal, $connect:expr) => {{
        let pool = $pool;
        let full = sqlx::migrate!($migrations);
        crate::foundation_conformance::through(&full, 44).run(&pool).await.unwrap();
        let snapshot: PublicDeckSnapshot = serde_json::from_value(
            examples::all_fixtures().into_iter().find(|(name, _)| *name == "public-deck-snapshot").unwrap().1,
        )
        .unwrap();
        let record = async |tx: &mut sqlx::Transaction<'_, _>,
                            id: &str,
                            author: &str,
                            status: &str,
                            version: i64,
                            snapshot: &PublicDeckSnapshot| {
            sqlx::query("INSERT INTO community_authors(public_author_id) VALUES($1) ON CONFLICT DO NOTHING")
                .bind(author)
                .execute(&mut **tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO community_catalog(public_deck_id,public_author_id,current_version,visibility)
                         VALUES($1,$2,$3,$4) ON CONFLICT (public_deck_id) DO NOTHING",
            )
            .bind(id)
            .bind(author)
            .bind(version)
            .bind(status)
            .execute(&mut **tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO community_versions(public_deck_id,public_version,snapshot_json,published_at_ms)
                         VALUES($1,$2,$3,0)",
            )
            .bind(id)
            .bind(version)
            .bind(serde_json::to_string(snapshot).unwrap())
            .execute(&mut **tx)
            .await
            .unwrap();
        };
        let text = |text: &str| PublicBlock::Text {
            text: text.into(),
            lang: None,
            title_lang: None,
            pronunciation_audio: None,
        };
        let code = |source: &str| PublicBlock::Code {
            source: source.into(),
            language: "shell".into(),
            highlight_lines: vec![],
        };
        let mut exercise = snapshot.clone();
        exercise.title = "终端练习".into();
        exercise.description = "Shell practice".into();
        exercise.language = "zh".into();
        exercise.tags = vec!["shell".into()];
        exercise.cards = vec![
            PublicCardSnapshot {
                front: vec![text("按名称查找文件")],
                back: vec![code("find . -name '*.txt'"), text("find checks each file")],
            },
            PublicCardSnapshot {
                front: vec![text("查看提交日志")],
                back: vec![code("git    log -n 2"), text("cmd:find")],
            },
            PublicCardSnapshot {
                front: vec![text("提取带引号的文件名")],
                back: vec![code("printf \"file\""), text("Use find to walk the tree.")],
            },
            PublicCardSnapshot { front: vec![text("Directory practice")], back: vec![code("find . -type d")] },
        ];
        let mut tx = pool.begin().await.unwrap();
        record(&mut tx, "exercise", "course", "published", 1, &exercise).await;
        tx.commit().await.unwrap();
        full.run(&pool).await.unwrap();
        let repo = $connect;
        let mut incidental = snapshot;
        incidental.title = "A note".into();
        incidental.description = "One can find more material elsewhere".into();
        incidental.cards = vec![PublicCardSnapshot {
            front: vec![text(&format!("{} \u{202e}Find a book {}", "context ".repeat(40), "there ".repeat(40)))],
            back: vec![],
        }];
        // 三条带前缀的普通正文若被误记为命令命中，描述权重会使这副卡组排在练习前。
        let prose = "cmd:echo is unrelated, but you can find more examples";
        incidental.cards.extend(vec![PublicCardSnapshot { front: vec![text(prose)], back: vec![] }; 3]);
        let mut tx = pool.begin().await.unwrap();
        record(&mut tx, "incidental", "reader", "published", 1, &incidental).await;
        incidental.cards.truncate(1);

        for (id, author, visibility, command) in [
            ("unpublished", "course", "unpublished", None),
            ("tombstone", "course", "tombstone", None),
            (
                "banned",
                "banned-author",
                "published",
                Some("UPDATE community_authors SET banned=1 WHERE public_author_id='banned-author'"),
            ),
            (
                "deck-down",
                "course",
                "published",
                Some("UPDATE community_catalog SET taken_down=1 WHERE public_deck_id='deck-down'"),
            ),
            (
                "version-down",
                "course",
                "published",
                Some("UPDATE community_versions SET taken_down=1 WHERE public_deck_id='version-down'"),
            ),
            (
                "previous",
                "course",
                "published",
                Some("UPDATE community_catalog SET current_version=2 WHERE public_deck_id='previous'"),
            ),
        ] {
            record(&mut tx, id, author, visibility, 1, &exercise).await;
            if id == "previous" {
                let mut empty = incidental.clone();
                empty.description.clear();
                empty.cards[0].front = vec![text("Other material")];
                record(&mut tx, id, author, visibility, 2, &empty).await;
            }
            if let Some(command) = command {
                sqlx::query(command).execute(&mut *tx).await.unwrap();
            }
        }

        tx.commit().await.unwrap();
        let query = PublicCatalogQuery { q: Some(" FiNd ".into()), limit: Some(1), ..Default::default() };
        let anon = CatalogViewer::Anonymous;
        let page = repo.search(anon, &query).await.unwrap();
        assert_eq!(page.items[0].public_deck_id, "exercise");
        let evidence = page.items[0].search_match.as_ref().unwrap();
        assert_eq!(evidence.matching_card_count, 4);
        assert_eq!(evidence.snippets, ["find . -name '*.txt'", "cmd:find", "find . -type d"]);
        let next = PublicCatalogQuery { cursor: page.next_cursor, ..query.clone() };
        assert!(next.cursor.is_some());
        let page = repo.search(anon, &next).await.unwrap();
        assert_eq!(page.items[0].public_deck_id, "incidental");
        let evidence = page.items[0].search_match.as_ref().unwrap();
        assert_eq!(evidence.matching_card_count, 4);
        assert!(evidence.snippets[1].contains("you can find more examples"));
        let snippet = &evidence.snippets[0];
        assert!(snippet.contains("Find a book"));
        assert!(!snippet.contains('\u{202e}'));
        assert!(snippet.chars().count() <= 120);
        assert!(page.next_cursor.is_none());

        for (phrase, expected) in [
            ("查找", 1),
            ("查找文", 1),
            ("git log", 1),
            ("-n", 1),
            ("-name", 1),
            ("find .", 2),
            ("cmd:find", 1),
            ("\"file\"", 1),
            ("终端", 0),
            ("practice", 1),
            ("shell", 0),
        ] {
            let query = PublicCatalogQuery { q: Some(phrase.into()), ..Default::default() };
            let items = repo.search(anon, &query).await.unwrap().items;
            assert_eq!(items.len(), 1, "{phrase}");
            assert_eq!(items[0].public_deck_id, "exercise", "{phrase}");
            assert_eq!(items[0].search_match.as_ref().unwrap().matching_card_count, expected, "{phrase}");
        }
        let prefix = PublicCatalogQuery { q: Some("-na".into()), ..Default::default() };
        assert!(repo.search(anon, &prefix).await.unwrap().items.is_empty());
        for raw in ["".to_owned(), " ".to_owned(), "find\u{0000}".to_owned(), "界".repeat(121)] {
            assert!(matches!(
                repo.search(anon, &PublicCatalogQuery { q: Some(raw), ..query.clone() }).await,
                Err(CoreError::Invalid(_))
            ));
        }
        for wrong in [
            PublicCatalogQuery { q: Some("git log".into()), ..next.clone() },
            PublicCatalogQuery { tag: Some("shell".into()), ..next.clone() },
            PublicCatalogQuery { limit: Some(51), ..query.clone() },
            PublicCatalogQuery { cursor: Some("f".repeat(1025)), ..query.clone() },
        ] {
            assert!(matches!(repo.search(anon, &wrong).await, Err(CoreError::Invalid(_))));
        }
        let filtered = PublicCatalogQuery {
            language: Some("zh".into()),
            difficulty: Some("introductory".into()),
            tag: Some("shell".into()),
            ..query.clone()
        };
        let page = repo.search(anon, &filtered).await.unwrap();
        assert_eq!(page.items[0].public_deck_id, "exercise");
        assert!(page.next_cursor.is_none());
        for wrong in [
            PublicCatalogQuery { language: Some("ja".into()), ..filtered.clone() },
            PublicCatalogQuery { tag: Some("absent".into()), ..filtered.clone() },
            PublicCatalogQuery { difficulty: Some("advanced".into()), ..filtered },
        ] {
            assert!(repo.search(anon, &wrong).await.unwrap().items.is_empty());
        }

        sqlx::query("INSERT INTO community_hidden_decks(user_id,public_deck_id) VALUES('viewer','exercise')")
            .execute(&pool)
            .await
            .unwrap();
        let viewer = CatalogViewer::Account { user_id: "viewer" };
        assert_eq!(repo.search(viewer, &query).await.unwrap().items[0].public_deck_id, "incidental");
        assert!(repo.search(viewer, &next).await.is_err());
        sqlx::query("INSERT INTO community_blocked_authors(user_id,public_author_id) VALUES('viewer','reader')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(repo.search(viewer, &query).await.unwrap().items.is_empty());
        sqlx::query("UPDATE community_catalog SET taken_down=1 WHERE public_deck_id='incidental'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(repo.search(anon, &next).await.unwrap().items.is_empty());

        let mut tx = pool.begin().await.unwrap();
        record(&mut tx, "exercise", "course", "published", 2, &incidental).await;
        sqlx::query("UPDATE community_catalog SET current_version=2 WHERE public_deck_id='exercise'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(
            repo.search(anon, &PublicCatalogQuery { q: Some("git log".into()), ..Default::default() })
                .await
                .unwrap()
                .items
                .is_empty()
        );
        let item = repo.search(anon, &query).await.unwrap().items.remove(0);
        assert_eq!(item.public_version, 2);
        assert_eq!(item.search_match.unwrap().matching_card_count, 1);

        // 常见词覆盖 5,000 张卡，直接匹配应排在所有普通命中之前。
        let mut bulk = incidental;
        bulk.cards = vec![PublicCardSnapshot { front: vec![text("Find the chapter")], back: vec![] }; 50];
        let mut tx = pool.begin().await.unwrap();
        for index in 0..100 {
            record(&mut tx, &format!("bulk-{index:02}"), "course", "published", 1, &bulk).await;
        }
        record(&mut tx, "zz-direct", "course", "published", 1, &exercise).await;
        tx.commit().await.unwrap();
        let query = PublicCatalogQuery { limit: Some(20), ..query };
        let mut cursor = None;
        for (page_number, first, last) in
            [(1, "zz-direct", "bulk-18"), (2, "bulk-19", "bulk-38"), (3, "bulk-39", "bulk-58")]
        {
            let query = PublicCatalogQuery { cursor, ..query.clone() };
            let start = std::time::Instant::now();
            let page = repo.search(anon, &query).await.unwrap();
            eprintln!("Broad search page {page_number} (5,000 fixture cards): {:?}", start.elapsed());
            assert_eq!(page.items.len(), 20);
            assert_eq!(page.items.first().unwrap().public_deck_id, first);
            assert_eq!(page.items.last().unwrap().public_deck_id, last);
            cursor = page.next_cursor;
            assert!(cursor.is_some());
        }
        pool.close().await;
    }};
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_community_search() {
    let url = format!("sqlite:file:search-{}?mode=memory&cache=shared", memoswish_core::ids::new_id());
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect(&url).await.unwrap();
    run_search_suite!(pool, "./migrations/sqlite", crate::sqlite::SqliteRepository::open_runtime(&url).await.unwrap());
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_search() {
    crate::pg_test_support::run_pg_test(|owner| async move {
        let url = crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").expect("PostgreSQL URL required");
        let fixture = owner.fixture(&url).await;
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect_with(fixture.options()).await.unwrap();
        run_search_suite!(pool, "./migrations/postgres", fixture.repository(2).await.unwrap());
        fixture.cleanup().await;
    });
}

// 访客刷流按主要语言分组：偏好语言在前，其余随后；分页不重复、不遗漏，游标绑定语言。
macro_rules! run_preview_language_suite {
    ($pool:expr, $migrations:literal, $connect:expr) => {{
        let pool = $pool;
        sqlx::migrate!($migrations).run(&pool).await.unwrap();
        let base: PublicDeckSnapshot = serde_json::from_value(
            examples::all_fixtures().into_iter().find(|(name, _)| *name == "public-deck-snapshot").unwrap().1,
        )
        .unwrap();
        let card = |text: &str| PublicCardSnapshot {
            front: vec![PublicBlock::Text {
                text: text.into(),
                lang: None,
                title_lang: None,
                pronunciation_audio: None,
            }],
            back: vec![],
        };
        let decks = [("a-zh", "zh-Hans", 2), ("b-en", "en-US", 2), ("c-ja", "ja", 1), ("d-en", "EN", 1)];
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO community_authors(public_author_id) VALUES('author')")
            .execute(&mut *tx)
            .await
            .unwrap();
        for (id, language, cards) in decks {
            let mut snapshot = base.clone();
            snapshot.language = language.into();
            snapshot.cards = (0..cards).map(|i| card(&format!("{id}-{i}"))).collect();
            sqlx::query(
                "INSERT INTO community_catalog(public_deck_id,public_author_id,current_version,visibility)
                 VALUES($1,'author',1,'published')",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO community_versions(public_deck_id,public_version,snapshot_json,published_at_ms)
                 VALUES($1,1,$2,0)",
            )
            .bind(id)
            .bind(serde_json::to_string(&snapshot).unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let repo = $connect;
        let anon = CatalogViewer::Anonymous;
        let walk = async |preferred: Option<&str>| {
            let mut seen = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let page = repo.previews(anon, cursor.as_deref(), 2, preferred).await.unwrap();
                assert!(page.items.len() <= 2);
                seen.extend(page.items.iter().map(|p| format!("{}#{}", p.public_deck_id, p.card_index)));
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
            seen
        };
        let by_id = ["a-zh#0", "a-zh#1", "b-en#0", "b-en#1", "c-ja#0", "d-en#0"];
        assert_eq!(walk(None).await, by_id);
        assert_eq!(walk(Some("en")).await, ["b-en#0", "b-en#1", "d-en#0", "a-zh#0", "a-zh#1", "c-ja#0"]);
        assert_eq!(walk(Some("en-GB")).await, ["b-en#0", "b-en#1", "d-en#0", "a-zh#0", "a-zh#1", "c-ja#0"]);
        assert_eq!(walk(Some("zh_CN")).await, ["a-zh#0", "a-zh#1", "b-en#0", "b-en#1", "c-ja#0", "d-en#0"]);
        // 无匹配语言时退回到按卡组排序的完整列表；非法标签视为未指定。
        assert_eq!(walk(Some("fr")).await, by_id);
        assert_eq!(walk(Some("e1!")).await, by_id);
        // 2.35 客户端保存的游标没有 group 字段，未指定语言时须从原位置继续。
        let first = repo.previews(anon, None, 2, None).await.unwrap();
        let current = first.next_cursor.unwrap();
        let (scope, mut position): (String, serde_json::Value) =
            serde_json::from_slice(&hex::decode(&current).unwrap()).unwrap();
        position.as_object_mut().unwrap().remove("group");
        let legacy = hex::encode(serde_json::to_vec(&(scope, position)).unwrap());
        let resumed = repo.previews(anon, Some(&legacy), 2, None).await.unwrap();
        let expected = repo.previews(anon, Some(&current), 2, None).await.unwrap();
        let ids = |page: &AnonymousCommunityFeed| {
            page.items.iter().map(|p| format!("{}#{}", p.public_deck_id, p.card_index)).collect::<Vec<_>>()
        };
        assert_eq!(ids(&resumed), ["b-en#0", "b-en#1"]);
        assert_eq!(ids(&resumed), ids(&expected));
        let english = repo.previews(anon, None, 2, Some("en")).await.unwrap().next_cursor.unwrap();
        assert!(matches!(repo.previews(anon, Some(&english), 2, Some("zh")).await, Err(CoreError::Invalid(_))));
        assert!(matches!(repo.previews(anon, Some(&english), 2, None).await, Err(CoreError::Invalid(_))));

        for (id, added, published) in [("a-zh", 0, 30), ("b-en", 7, 10), ("c-ja", 7, 40), ("d-en", 2, 30)] {
            for (sql, value) in [
                ("UPDATE community_catalog SET added_by_count=$2 WHERE public_deck_id=$1", added),
                ("UPDATE community_versions SET published_at_ms=$2 WHERE public_deck_id=$1", published),
            ] {
                sqlx::query(sql).bind(id).bind(value as i64).execute(&pool).await.unwrap();
            }
        }
        let reader = AccountPrincipal {
            session_id: None,
            session_access_hash: None,
            legacy_issued_at: None,
            user_id: "reader".into(),
            generation: 0,
        };
        let catalog = async |sort: Option<CatalogSort>, language: Option<&str>, limit: u32| {
            let mut seen = Vec::new();
            let mut query = PublicCatalogQuery {
                sort,
                language: language.map(Into::into),
                limit: Some(limit),
                ..Default::default()
            };
            loop {
                let page = repo.list(&reader, &query).await.unwrap();
                seen.extend(page.items.into_iter().map(|deck| deck.public_deck_id));
                query.cursor = page.next_cursor;
                if query.cursor.is_none() {
                    break seen;
                }
            }
        };
        for limit in [1, 2, 3, 50] {
            assert_eq!(catalog(None, None, limit).await, ["a-zh", "b-en", "c-ja", "d-en"]);
            assert_eq!(catalog(Some(CatalogSort::Popular), None, limit).await, ["b-en", "c-ja", "d-en", "a-zh"]);
            assert_eq!(catalog(Some(CatalogSort::Newest), None, limit).await, ["c-ja", "a-zh", "d-en", "b-en"]);
        }
        assert_eq!(catalog(Some(CatalogSort::Popular), Some("ja"), 1).await, ["c-ja"]);
        let popular = PublicCatalogQuery { sort: Some(CatalogSort::Popular), limit: Some(1), ..Default::default() };
        let cursor = repo.list(&reader, &popular).await.unwrap().next_cursor;
        let mixed = PublicCatalogQuery { sort: Some(CatalogSort::Newest), cursor, ..popular };
        assert!(matches!(repo.list(&reader, &mixed).await, Err(CoreError::Invalid(_))));
        pool.close().await;
    }};
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_community_preview_language() {
    let url = format!("sqlite:file:previews-{}?mode=memory&cache=shared", memoswish_core::ids::new_id());
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect(&url).await.unwrap();
    run_preview_language_suite!(
        pool,
        "./migrations/sqlite",
        crate::sqlite::SqliteRepository::open_runtime(&url).await.unwrap()
    );
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_preview_language() {
    crate::pg_test_support::run_pg_test(|owner| async move {
        let url = crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").expect("PostgreSQL URL required");
        let fixture = owner.fixture(&url).await;
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect_with(fixture.options()).await.unwrap();
        run_preview_language_suite!(pool, "./migrations/postgres", fixture.repository(2).await.unwrap());
        fixture.cleanup().await;
    });
}

async fn card_report_suite(repo: &impl Repository, replace_receipt: impl AsyncFn(&Principal, &str, String)) {
    let (author, account) = session(repo).await;
    let (learner, reader) = session(repo).await;
    let (_, another_reader) = session(repo).await;
    let tenant = &author.tenant_id;
    let deck = examples::sample_deck();
    let mut first = examples::sample_card();
    first.tts = None;
    first.back.blocks = vec![ContentBlock::text("Original explanation")];
    let mut second = first.clone();
    second.id = memoswish_core::ids::new_id();
    second.back.blocks = vec![ContentBlock::text("Second explanation")];
    repo.insert_deck_with_cards(tenant, &deck, &[first.clone(), second.clone()]).await.unwrap();
    let mut req = proposal_request();
    req.source_deck_id.clone_from(&deck.id);
    req.source_deck_revision = 1;
    req.cards = [&first, &second]
        .map(|card| CommunitySourceCard { card_id: card.id.clone(), revision: card.revision, public_tags: vec![] })
        .to_vec();
    req.target = PublicationTarget::Publish {};
    let publish = async |request: &CommunityProposalRequest| {
        let staged =
            repo.propose(tenant, &author, request, None, DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES).await.unwrap();
        repo.approve(tenant, &author, &approval(&staged), None).await.unwrap()
    };
    let published = publish(&req).await;
    let id = &published.public_deck_id;
    let report = CommunityReport {
        public_deck_id: id.clone(),
        public_version: 1,
        card_id: Some("card-1".into()),
        reason: "incorrect_content".into(),
        note: Some("author must not receive this note".into()),
    };

    assert!(matches!(
        repo.report(&reader, &CommunityReport { card_id: Some("card-3".into()), ..report.clone() }).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        repo.report(&reader, &CommunityReport { public_version: 99, ..report.clone() }).await,
        Err(CoreError::NotFound(_))
    ));
    for note in ["x".repeat(501), "a\nb".into(), "\u{0000}".into()] {
        assert!(matches!(
            repo.report(&reader, &CommunityReport { note: Some(note), ..report.clone() }).await,
            Err(CoreError::Invalid(_))
        ));
    }
    let (a, b) = tokio::join!(repo.report(&reader, &report), repo.report(&reader, &report));
    a.unwrap();
    b.unwrap();
    repo.report(&another_reader, &CommunityReport { reason: "unclear".into(), ..report.clone() }).await.unwrap();
    repo.report(
        &reader,
        &CommunityReport { reason: "unsafe".into(), card_id: Some("card-2".into()), ..report.clone() },
    )
    .await
    .unwrap();
    repo.report(&reader, &CommunityReport { reason: "abuse".into(), card_id: None, note: None, ..report.clone() })
        .await
        .unwrap();

    let copy = repo
        .fork(
            &learner.tenant_id,
            &learner,
            &CommunityFork { public_deck_id: id.clone(), public_version: 1 },
            None,
            None,
        )
        .await
        .unwrap();
    let copies = repo.list_cards(&learner.tenant_id, Some(&copy.deck_id), 10, 0).await.unwrap();
    let mut targets = Vec::new();
    let spoof = serde_json::json!({"public_deck_id": id, "public_version": 1, "card_id": "card-99"});
    for (index, card) in copies.into_iter().enumerate() {
        let (req, page) = issue_report_test_card(repo, &learner, card, index == 1).await;
        let item = &page.items[0];
        let target = item.community_report_target.as_ref().unwrap();
        assert_eq!(target.public_deck_id, *id);
        assert_eq!(target.public_version, 1);
        assert!(!item.card.attributes.contains_key("community_report_target"));
        targets.push(target.card_id.clone());
        assert_eq!(
            crate::feed_issuance_conformance::committed(repo.feed_issuance(&learner, &req, None).await.unwrap()),
            page
        );

        // 模拟旧开发回执，包括混排和普通形状，并注入两种不可信目标。
        let mut old = serde_json::to_value(&page).unwrap();
        if index == 1 {
            old["mix"] = serde_json::json!({"previews": [], "credit": 0, "issued_ms": 0});
        }
        old["items"][0]["card"]["attributes"]["community_report_target"] = spoof.clone();
        old["items"][0]["community_report_target"] = spoof.clone();
        replace_receipt(&learner, &page.session_id, old.to_string()).await;
        assert_eq!(
            crate::feed_issuance_conformance::committed(repo.feed_issuance(&learner, &req, None).await.unwrap()),
            page
        );
    }
    targets.sort();
    assert_eq!(targets, ["card-1", "card-2"]);

    let mut custom = examples::sample_card();
    custom.id = memoswish_core::ids::new_id();
    custom.deck_id.clone_from(&copy.deck_id);
    custom.attributes.insert("community_report_target".into(), spoof);
    custom.attributes.insert("community_origin".into(), serde_json::json!({"public_deck_id": id, "public_version": 1}));
    repo.insert_card(&learner.tenant_id, &custom).await.unwrap();
    let (feed_request, page) = issue_report_test_card(repo, &learner, custom.clone(), false).await;
    assert_eq!(page.items[0].card.attributes, custom.attributes);
    assert!(page.items[0].community_report_target.is_none());
    assert_eq!(
        crate::feed_issuance_conformance::committed(repo.feed_issuance(&learner, &feed_request, None).await.unwrap()),
        page
    );

    let q = CommunityListQuery { limit: Some(1), cursor: None };
    let page = repo.owner_card_reports(tenant, &author, &q).await.unwrap();
    assert_eq!(page.groups.len(), 1);
    assert_eq!(page.groups[0].snapshot, published.snapshot.cards[0]);
    assert_eq!(page.groups[0].categories, [("incorrect_content".into(), 1), ("unclear".into(), 1)].into());
    let wire = serde_json::to_string(&page).unwrap();
    for private in [&reader.user_id, &another_reader.user_id, &learner.tenant_id, report.note.as_ref().unwrap()] {
        assert!(!wire.contains(private));
    }
    let cursor = page.next_cursor.unwrap();
    let paged = CommunityListQuery { cursor: Some(cursor), ..q };
    assert_eq!(repo.owner_card_reports(tenant, &author, &paged).await.unwrap().groups[0].target.card_id, "card-2");
    assert!(repo.owner_card_reports(&learner.tenant_id, &learner, &paged).await.is_err());
    assert!(repo.owner_card_reports(&learner.tenant_id, &learner, &q).await.unwrap().groups.is_empty());
    assert!(repo.owner_card_reports(tenant, &learner, &q).await.is_err());
    let api_token = Principal { via: "api_token".into(), ..author.clone() };
    assert!(repo.owner_card_reports(tenant, &api_token, &q).await.is_err());

    // 只改顺序时，原卡报告保持打开。新版的同一位置对应另一张卡。
    req.target = PublicationTarget::Update { public_deck_id: id.clone(), expected_version: 1 };
    req.cards.swap(0, 1);
    let reordered = publish(&req).await;
    assert_eq!(repo.owner_card_reports(tenant, &author, &q).await.unwrap().groups[0].target.public_version, 1);
    repo.report(&reader, &CommunityReport { public_version: reordered.public_version, note: None, ..report.clone() })
        .await
        .unwrap();

    let mut draft: CardDraft = serde_json::from_value(serde_json::to_value(&first).unwrap()).unwrap();
    draft.expected_revision = Some(first.revision);
    draft.back.blocks = vec![ContentBlock::text("Corrected explanation")];
    let edited = repo
        .mutate_cards(tenant, &[memoswish_core::content::CardMutation::Draft { id: first.id, draft }])
        .await
        .unwrap();
    req.cards[1].revision = edited[0].revision;
    req.target = PublicationTarget::Update { public_deck_id: id.clone(), expected_version: 2 };
    let corrected = publish(&req).await;
    assert_eq!(corrected.public_version, 3);
    let open = repo
        .owner_card_reports(tenant, &author, &CommunityListQuery { limit: None, cursor: None })
        .await
        .unwrap()
        .groups;
    assert_eq!(
        open.iter().map(|g| (g.target.public_version, g.target.card_id.as_str())).collect::<Vec<_>>(),
        [(1, "card-2"), (2, "card-1")]
    );
    repo.report(&account, &report).await.unwrap();
    let operator =
        CommunityOperator::from_pinned_session(account.clone(), std::slice::from_ref(&account.user_id)).unwrap();
    let reports = repo.reports(&operator, None, 50).await.unwrap();
    assert_eq!(reports.len(), 6);
    let corrected_reports = reports.iter().filter(|r| r.resolved_in_version == Some(3)).collect::<Vec<_>>();
    assert_eq!(corrected_reports.len(), 3);
    assert!(
        corrected_reports
            .iter()
            .all(|r| r.report.public_version == 1 && r.card_snapshot.as_ref() == Some(&published.snapshot.cards[0]))
    );
    assert!(corrected_reports.iter().any(|r| r.reporter_user_id == reader.user_id && r.report.note == report.note));
}

async fn issue_report_test_card(
    repo: &impl Repository,
    p: &Principal,
    card: Card,
    mixed: bool,
) -> (memoswish_core::repo::FeedIssuanceRequest, FeedPage) {
    use crate::feed_issuance_conformance::{candidate, committed, first};
    let mut request = first();
    request.query.include_community = mixed.then_some(true);
    request.query.deck_id = Some(card.deck_id.clone());
    let mut candidate = candidate(repo, p, &request, false).await;
    candidate.successor.recent_card_ids = vec![card.id.clone()];
    candidate.page.items[0].card = card;
    let page = committed(repo.feed_issuance(p, &request, Some(&candidate)).await.unwrap());
    (request, page)
}

macro_rules! check_card_reports {
    ($repo:expr) => {{
        let repo = $repo;
        card_report_suite(&repo, async |p, session, page| {
            let result = sqlx::query(
                "UPDATE feed_page_receipts SET page=$1 WHERE tenant_id=$2 AND user_id=$3 AND session_id=$4",
            )
            .bind(page)
            .bind(&p.tenant_id)
            .bind(&p.user_id)
            .bind(session)
            .execute(repo.pool())
            .await
            .unwrap();
            assert_eq!(result.rows_affected(), 1);
        })
        .await;
    }};
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_community_card_reports() {
    check_card_reports!(crate::sqlite::SqliteRepository::in_memory().await.unwrap());
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_community_card_reports() {
    crate::pg_test_support::run_pg_test(|owner| async move {
        let url = crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").expect("PostgreSQL URL required");
        let fixture = owner.fixture(&url).await;
        check_card_reports!(fixture.repository(4).await.unwrap());
        fixture.cleanup().await;
    });
}
