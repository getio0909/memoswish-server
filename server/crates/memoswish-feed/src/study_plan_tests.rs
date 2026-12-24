async fn set_daily_limit(
    feed: &FeedService,
    p: &Principal,
    limit: Option<u32>,
) -> memoswish_protocol::LearnerPreferences {
    let revision = feed.learner_preferences(p).await.unwrap().revision;
    feed.set_retention(
        p,
        &memoswish_protocol::RetentionCommand {
            expected_revision: revision,
            new_cards_per_day: Some(limit),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn daily_limit_caps_cards_that_were_never_shown() {
    let (feed, _repo, p) = seeded(10).await;
    let page = |request: &str| {
        let query = FeedQuery { request_id: Some(request.into()), limit: Some(10), ..Default::default() };
        let (feed, p) = (feed.clone(), p.clone());
        async move {
            let page = feed.next_page(&p, &query).await.unwrap();
            page.items.into_iter().map(|item| item.card.id).collect::<HashSet<_>>()
        }
    };
    let saved = set_daily_limit(&feed, &p, Some(0)).await;
    assert_eq!((saved.new_cards_per_day, saved.new_cards_today), (Some(0), Some(0)));
    assert!(page("none").await.is_empty());

    set_daily_limit(&feed, &p, Some(3)).await;
    let first = page("three").await;
    assert_eq!(first.len(), 3);
    assert_eq!(feed.learner_preferences(&p).await.unwrap().new_cards_today, Some(3));
    // 名额用完后仍可继续学已经出现过的新卡，但不再引入其他新卡。
    let second = page("again").await;
    assert!(!second.is_empty());
    assert!(second.is_subset(&first));
    assert_eq!(feed.learner_preferences(&p).await.unwrap().new_cards_today, Some(3));
    // 预览展示完整候选，不受上限影响，也不占用名额。
    let preview = feed.preview(&p, &FeedQuery { limit: Some(10), ..Default::default() }).await.unwrap();
    assert_eq!(preview.items.len(), 4);
    assert!(preview.items.iter().any(|item| !first.contains(&item.card.id)));

    // 复习过的卡片不占名额；当天提高上限立即生效。
    let mut batch = examples::sample_feedback_batch();
    batch.events = first.iter().enumerate().map(|(slot, id)| event(id, slot as u64, 4_000, 1)).collect();
    assert_eq!(feed.record_feedback(&p, &batch).await.unwrap().accepted, 3);
    set_daily_limit(&feed, &p, Some(5)).await;
    let raised = page("raised").await;
    assert_eq!(raised.difference(&first).count(), 2);

    let unlimited = set_daily_limit(&feed, &p, None).await;
    assert_eq!((unlimited.new_cards_per_day, unlimited.new_cards_today), (None, Some(5)));
    assert!(page("unlimited").await.difference(&first).count() > 2);
}

#[tokio::test]
async fn activity_groups_reviews_by_the_learners_calendar_day() {
    let (feed, _repo, p) = seeded(6).await;
    let activity = |days, offset, deck: Option<&str>| {
        let query = memoswish_protocol::LearningActivityQuery {
            days: Some(days),
            utc_offset_minutes: Some(offset),
            deck_id: deck.map(str::to_owned),
        };
        let (feed, p) = (feed.clone(), p.clone());
        async move { feed.learning_activity(&p, &query).await }
    };
    let counts = |activity: &memoswish_protocol::LearningActivity| {
        activity.reviews.iter().map(|day| day.count).collect::<Vec<_>>()
    };
    let empty = activity(2, 0, None).await.unwrap();
    assert_eq!((empty.today.as_str(), empty.streak_days), ("2026-11-07", 0));
    assert_eq!(counts(&empty), [0, 0]);
    assert_eq!(empty.reviews[0].date, "2026-11-06");
    assert_eq!(empty.upcoming.len(), 7);
    assert_eq!((empty.upcoming[0].date.as_str(), empty.upcoming[6].date.as_str()), ("2026-11-07", "2026-11-13"));

    let mut batch = examples::sample_feedback_batch();
    batch.events = [("card-000", "2026-11-05T10:00:00Z"), ("card-001", "2026-11-06T23:30:00Z")]
        .into_iter()
        .enumerate()
        .map(|(slot, (card, shown))| {
            let mut reviewed = event(card, slot as u64, 4_000, 1);
            reviewed.shown_at = shown.parse().unwrap();
            reviewed
        })
        .collect();
    // 挂机不产生评分，不算复习。
    let mut idle = event("card-002", 2, 200_000, 0);
    idle.shown_at = "2026-11-04T10:00:00Z".parse().unwrap();
    batch.events.push(idle);
    assert_eq!(feed.record_feedback(&p, &batch).await.unwrap().accepted, 3);

    // 今天还没有复习时，连续天数算到昨天。
    let utc = activity(4, 0, None).await.unwrap();
    assert_eq!(counts(&utc), [0, 1, 1, 0]);
    assert_eq!(utc.streak_days, 2);
    assert_eq!(utc.upcoming.iter().map(|day| day.count).sum::<u32>(), 2);
    // 往东一小时，23:30 的复习落在当地的今天，中间空出一天。
    let east = activity(4, 60, None).await.unwrap();
    assert_eq!(counts(&east), [0, 1, 0, 1]);
    assert_eq!(east.streak_days, 1);

    let deck = examples::sample_deck().id;
    assert_eq!(counts(&activity(4, 0, Some(&deck)).await.unwrap()), counts(&utc));
    let other = activity(4, 0, Some("missing")).await.unwrap();
    assert_eq!((counts(&other), other.streak_days), (vec![0; 4], 0));
    for (days, offset) in [(0, 0), (367, 0), (30, 841), (30, -841)] {
        assert!(matches!(activity(days, offset, None).await, Err(CoreError::Invalid(_))));
    }
}

#[tokio::test]
async fn decks_outside_the_study_list_leave_all_but_keep_progress() {
    let (feed, repo, p) = seeded(3).await;
    let first = examples::sample_deck().id;
    let other = Deck { id: "other-deck".into(), card_count: 0, ..examples::sample_deck() };
    repo.insert_deck(&p.tenant_id, &other).await.unwrap();
    for i in 0..2 {
        let mut card = examples::sample_card();
        card.id = format!("other-{i}");
        card.deck_id = other.id.clone();
        repo.insert_card(&p.tenant_id, &card).await.unwrap();
    }
    for card_id in ["card-000", "other-0"] {
        repo.upsert_memory(&MemoryState {
            tenant_id: p.tenant_id.clone(),
            user_id: p.user_id.clone(),
            card_id: card_id.into(),
            stability: 2.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(test_now() - Duration::days(3)),
            due: Some(test_now() - Duration::days(1)),
            starred: false,
            last_rating: Some(3),
        })
        .await
        .unwrap();
    }
    let page = |request: &str, deck: Option<&str>| {
        let query = FeedQuery {
            request_id: Some(request.into()),
            deck_id: deck.map(str::to_owned),
            limit: Some(10),
            ..Default::default()
        };
        let (feed, p) = (feed.clone(), p.clone());
        async move {
            let page = feed.next_page(&p, &query).await.unwrap();
            page.items.into_iter().map(|item| item.card.id).collect::<HashSet<_>>()
        }
    };
    let deck = |list: &memoswish_protocol::StudyList, id: &str| {
        list.decks.iter().find(|deck| deck.deck_id == id).cloned().unwrap()
    };
    // 没有设置过的卡组都在清单内，升级后队列不变。
    let list = feed.study_list(&p).await.unwrap();
    assert!(list.decks.iter().all(|deck| deck.in_study_list && deck.revision == 0));
    let counts = |deck: memoswish_protocol::StudyDeck| (deck.total_cards, deck.due_cards, deck.new_cards);
    assert_eq!(counts(deck(&list, &first)), (3, 1, 2));
    assert_eq!(counts(deck(&list, &other.id)), (2, 1, 1));
    assert!(page("all", None).await.iter().any(|id| id.starts_with("other-")));
    let before = feed.stats(&p).await.unwrap();
    assert_eq!(before.due_cards, 2);

    let command = memoswish_protocol::StudyDeckCommand { expected_revision: 0, in_study_list: false };
    let saved = feed.set_study_deck(&p, &other.id, &command).await.unwrap();
    assert_eq!((saved.revision, saved.in_study_list), (1, false));
    assert!(matches!(feed.set_study_deck(&p, &other.id, &command).await, Err(CoreError::Conflict(_))));
    assert!(matches!(feed.set_study_deck(&p, "missing", &command).await, Err(CoreError::NotFound(_))));
    assert!(page("without", None).await.iter().all(|id| id.starts_with("card-")));
    let stats = feed.stats(&p).await.unwrap();
    assert_eq!((stats.due_cards, stats.total_cards, stats.seen_cards), (1, before.total_cards, before.seen_cards));
    let upcoming = feed.learning_activity(&p, &Default::default()).await.unwrap().upcoming;
    assert_eq!(upcoming.iter().map(|day| day.count).sum::<u32>(), 1);
    // 仍能单独学习，清单也继续显示它现在有多少可学。
    assert_eq!(page("only-other", Some(&other.id)).await.len(), 2);
    let paused = deck(&feed.study_list(&p).await.unwrap(), &other.id);
    assert!(!paused.in_study_list);
    assert_eq!(counts(paused), (2, 1, 1));

    let restore = memoswish_protocol::StudyDeckCommand { expected_revision: 1, in_study_list: true };
    feed.set_study_deck(&p, &other.id, &restore).await.unwrap();
    assert_eq!(feed.stats(&p).await.unwrap(), before);
    assert_eq!(repo.get_memory(&p.tenant_id, &p.user_id, "other-0").await.unwrap().unwrap().reps, 1);
}

#[tokio::test]
async fn hidden_cards_do_not_count_as_due() {
    let (feed, repo, p) = seeded(1).await;
    repo.upsert_memory(&MemoryState {
        tenant_id: p.tenant_id.clone(),
        user_id: p.user_id.clone(),
        card_id: "card-000".into(),
        stability: 2.0,
        difficulty: 5.0,
        reps: 1,
        lapses: 0,
        exposures: 1,
        last_review: Some(test_now() - Duration::days(3)),
        due: Some(test_now() - Duration::days(1)),
        starred: false,
        last_rating: Some(3),
    })
    .await
    .unwrap();
    assert_eq!(feed.stats(&p).await.unwrap().due_cards, 1);
    feed.set_card_control(
        &p,
        "card-000",
        &memoswish_protocol::CardControlCommand {
            expected_revision: 0,
            action: memoswish_protocol::CardControlAction::Suspend,
        },
    )
    .await
    .unwrap();
    let stats = feed.stats(&p).await.unwrap();
    assert_eq!((stats.due_cards, stats.seen_cards, stats.total_cards), (0, 1, 1));
}

#[tokio::test]
async fn study_mode_finishes_due_cards_before_anything_else() {
    let (feed, repo, p) = seeded(12).await;
    // 越久没复习的越可能忘记，应当先出现。
    for (i, days) in [(9, 3), (10, 9), (11, 6)] {
        repo.upsert_memory(&MemoryState {
            tenant_id: p.tenant_id.clone(),
            user_id: p.user_id.clone(),
            card_id: format!("card-{i:03}"),
            stability: 2.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(test_now() - Duration::days(days)),
            due: Some(test_now() - Duration::days(1)),
            starred: false,
            last_rating: Some(3),
        })
        .await
        .unwrap();
    }
    for deck_id in [None, Some(examples::sample_deck().id)] {
        let query = FeedQuery { mode: Some("study".into()), deck_id, limit: Some(6), ..Default::default() };
        let page = feed.next_page(&p, &query).await.unwrap();
        let ids: Vec<_> = page.items.iter().map(|item| item.card.id.as_str()).collect();
        let due: HashSet<_> = ids[..3].iter().copied().collect();
        assert_eq!(due, HashSet::from(["card-009", "card-010", "card-011"]));
        assert!(page.items[3..].iter().all(|item| item.reason == FeedReason::New));
        // 投递绑定与混排页一致：反馈缺少投递身份时不记入。
        let mut batch = examples::sample_feedback_batch();
        batch.session_id = page.session_id.clone();
        batch.events = vec![event(&page.items[0].card.id, page.items[0].slot, 4_000, 1)];
        assert_eq!(feed.record_feedback(&p, &batch).await.unwrap().rejected[0].reason, "learning delivery required");
        let restart = FeedQuery { session_id: Some(page.session_id), ..query };
        assert!(matches!(feed.next_page(&p, &restart).await, Err(CoreError::Invalid(_))));
    }
}
