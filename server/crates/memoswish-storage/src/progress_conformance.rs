//! 进度只恢复到还没有复习过的卡片，并能找到导入后换了 ID 的卡片。
use memoswish_core::{CoreError, repo::*};
use memoswish_protocol::*;

async fn suite(repo: &impl Repository) {
    let p = crate::feed_issuance_conformance::seed(repo).await;
    let card = examples::sample_card();
    let deck = card.deck_id.clone();
    assert!(repo.deck_progress(&p, &deck).await.unwrap().cards.is_empty());
    assert!(matches!(repo.deck_progress(&p, "missing").await, Err(CoreError::NotFound(_))));

    let mut imported = examples::sample_card();
    imported.id = memoswish_core::ids::new_id();
    imported.content = Some(ContentMetadata {
        publication: "published".into(),
        observed_generation: None,
        provenance: ContentProvenance { source_id: Some("card-on-the-other-server".into()), ..Default::default() },
    });
    repo.insert_card(&p.tenant_id, &imported).await.unwrap();

    let at = examples::sample_feedback_batch().sent_at;
    let entry = CardProgress { card_id: "card-on-the-other-server".into(), ..examples::sample_card_progress() };
    let wanted = DeckProgress {
        card_count: None,
        cards: vec![
            entry.clone(),
            CardProgress { card_id: card.id.clone(), suspended: true, ..Default::default() },
            CardProgress { card_id: "not-here".into(), starred: true, ..Default::default() },
        ],
    };
    let receipt = repo.restore_deck_progress(&p, &deck, &wanted).await.unwrap();
    assert_eq!(receipt, DeckProgressReceipt { restored: 2, skipped: 1 });
    let state = repo.get_memory(&p.tenant_id, &p.user_id, &imported.id).await.unwrap().unwrap();
    assert_eq!((state.reps, state.lapses, state.starred), (4, 1, true));
    assert_eq!((state.last_review, state.due), (Some(at), entry.due));
    assert!(repo.card_control(&p.tenant_id, &p, &card.id).await.unwrap().suspended);

    let saved = repo.deck_progress(&p, &deck).await.unwrap();
    assert_eq!((saved.card_count, saved.cards.len()), (Some(2), 2));
    let position = saved.cards.iter().find(|saved| saved.card_id == imported.id).unwrap().position;
    let expected = CardProgress { card_id: imported.id.clone(), position, ..entry.clone() };
    assert!(saved.cards.contains(&expected));

    // 旧备份里没有收藏的卡片，在这里已经收藏时保持收藏。
    let mut favorite = examples::sample_card();
    favorite.id = memoswish_core::ids::new_id();
    repo.insert_card(&p.tenant_id, &favorite).await.unwrap();
    let star = CardProgress { card_id: favorite.id.clone(), starred: true, ..Default::default() };
    let request = DeckProgress { card_count: None, cards: vec![star] };
    assert_eq!(repo.restore_deck_progress(&p, &deck, &request).await.unwrap().restored, 1);
    let plain = CardProgress { card_id: favorite.id.clone(), starred: false, ..entry.clone() };
    let request = DeckProgress { card_count: None, cards: vec![plain] };
    assert_eq!(repo.restore_deck_progress(&p, &deck, &request).await.unwrap().restored, 1);
    let state = repo.get_memory(&p.tenant_id, &p.user_id, &favorite.id).await.unwrap().unwrap();
    assert_eq!((state.reps, state.starred), (4, true));

    // 已有复习记录的卡片不被旧备份覆盖。
    let older =
        DeckProgress { card_count: None, cards: vec![CardProgress { stability: 1.0, reps: 1, lapses: 0, ..expected }] };
    let receipt = repo.restore_deck_progress(&p, &deck, &older).await.unwrap();
    assert_eq!(receipt, DeckProgressReceipt { restored: 0, skipped: 1 });
    assert_eq!(repo.get_memory(&p.tenant_id, &p.user_id, &imported.id).await.unwrap().unwrap().reps, 4);

    for broken in [
        CardProgress { stability: f64::NAN, ..entry.clone() },
        CardProgress { difficulty: 11.0, ..entry.clone() },
        CardProgress { last_review: None, ..entry.clone() },
        CardProgress { last_review: Some(chrono::Utc::now() + chrono::Duration::days(3)), ..entry.clone() },
        CardProgress { last_rating: Some(9), ..entry.clone() },
    ] {
        let request = DeckProgress { card_count: None, cards: vec![broken] };
        assert!(matches!(repo.restore_deck_progress(&p, &deck, &request).await, Err(CoreError::Invalid(_))));
    }
    let twice = DeckProgress { card_count: None, cards: vec![entry.clone(), entry] };
    assert!(matches!(repo.restore_deck_progress(&p, &deck, &twice).await, Err(CoreError::Invalid(_))));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_progress_conformance() {
    suite(&crate::sqlite::SqliteRepository::in_memory().await.unwrap()).await;
}
#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires isolated PostgreSQL schema"]
fn postgres_progress_conformance() {
    crate::pg_test_support::run_pg_test(|owner| async move {
        let fixture = owner.fixture(&crate::test_environment::var("MEMOSWISH_TEST_POSTGRES_URL").unwrap()).await;
        let repo = fixture.repository(2).await.unwrap();
        suite(&repo).await;
        repo.pool().close().await;
        fixture.cleanup().await;
    });
}
