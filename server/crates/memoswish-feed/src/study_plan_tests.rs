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
