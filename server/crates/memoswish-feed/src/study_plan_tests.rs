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
    // 只发出、还没学过的不算今天学的新卡。
    assert_eq!(feed.learner_preferences(&p).await.unwrap().new_cards_today, Some(0));
    // 名额用完后仍可继续学已经出现过的新卡，但不再引入其他新卡。
    let second = page("again").await;
    assert!(!second.is_empty());
    assert!(second.is_subset(&first));
    // 预览展示完整候选，不受上限影响，也不占用名额。
    let preview = feed.preview(&p, &FeedQuery { limit: Some(10), ..Default::default() }).await.unwrap();
    assert_eq!(preview.items.len(), 4);
    assert!(preview.items.iter().any(|item| !first.contains(&item.card.id)));

    // 复习过的卡片不占名额；当天提高上限立即生效。
    let mut batch = examples::sample_feedback_batch();
    batch.events = first.iter().enumerate().map(|(slot, id)| event(id, slot as u64, 4_000, 1)).collect();
    assert_eq!(feed.record_feedback(&p, &batch).await.unwrap().accepted, 3);
    let raised = set_daily_limit(&feed, &p, Some(5)).await;
    assert_eq!(raised.new_cards_today, Some(3));
    let raised = page("raised").await;
    assert_eq!(raised.difference(&first).count(), 2);

    let unlimited = set_daily_limit(&feed, &p, None).await;
    assert_eq!((unlimited.new_cards_per_day, unlimited.new_cards_today), (None, Some(3)));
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
    // 往东一小时已经过了零点，仍是同一个学习日：熬夜学习不会断开连续天数。
    let late = activity(4, 60, None).await.unwrap();
    assert_eq!((counts(&late), late.streak_days), (counts(&utc), 2));
    // 往东五小时，23:30 的复习落在当地的今天，中间空出一天。
    let east = activity(4, 300, None).await.unwrap();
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
    let list = feed.study_list(&p, crate::StudyDay::default()).await.unwrap();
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
    let paused = deck(&feed.study_list(&p, crate::StudyDay::default()).await.unwrap(), &other.id);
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

/// 以可调时钟学习：取下一页，或按给定结果回答一张卡片。
struct Study {
    feed: FeedService,
    repo: Arc<dyn Repository>,
    p: Principal,
    time: Arc<Mutex<DateTime<Utc>>>,
}

impl Study {
    async fn new(cards: usize) -> Self {
        let (_, repo, p) = seeded(cards).await;
        let time = Arc::new(Mutex::new(test_now()));
        let clock = time.clone();
        let feed =
            FeedService::new(repo.clone(), FeedConfig::default(), Arc::new(move || *clock.lock().unwrap())).unwrap();
        Self { feed, repo, p, time }
    }

    fn wait(&self, duration: Duration) {
        *self.time.lock().unwrap() += duration;
    }

    async fn page(&self, mode: &str, after: Option<&FeedPage>) -> FeedPage {
        let query = FeedQuery {
            mode: Some(mode.into()),
            session_id: after.map(|page| page.session_id.clone()),
            cursor: after.map(|page| page.next_cursor.clone()),
            limit: Some(10),
            ..Default::default()
        };
        self.feed.next_page(&self.p, &query).await.unwrap()
    }

    /// 前 `count` 张卡片在 `away` 复习过、早已到期，编号越大记得越牢。
    async fn overdue(&self, count: u32, away: DateTime<Utc>) {
        for i in 0..count {
            let memory = MemoryState {
                tenant_id: self.p.tenant_id.clone(),
                user_id: self.p.user_id.clone(),
                card_id: format!("card-{i:03}"),
                stability: 1.0 + f64::from(i),
                difficulty: 5.0,
                reps: 3,
                lapses: 0,
                exposures: 3,
                last_review: Some(away),
                due: Some(away + Duration::days(1)),
                starred: false,
                last_rating: Some(3),
            };
            self.repo.upsert_memory(&memory).await.unwrap();
        }
    }

    async fn answer(&self, page: &FeedPage, index: usize, remembered: bool) {
        self.answer_after(page, index, remembered, 4).await;
    }

    async fn answer_after(&self, page: &FeedPage, index: usize, remembered: bool, seconds: i64) {
        self.view(page, index, remembered, Duration::seconds(seconds)).await;
    }

    async fn view(&self, page: &FeedPage, index: usize, remembered: bool, dwell: Duration) {
        self.wait(dwell + Duration::seconds(1));
        let item = &page.items[index];
        let now = *self.time.lock().unwrap();
        let mut answer = event(&item.card.id, item.slot, u32::try_from(dwell.num_milliseconds()).unwrap(), 1);
        answer.event_id = format!("{}-{}-{}", page.session_id, item.slot, now.timestamp_millis());
        answer.delivery_id = item.delivery_id.clone();
        answer.shown_at = now - dwell;
        answer.recall_failed = !remembered;
        let mut batch = examples::sample_feedback_batch();
        batch.session_id = page.session_id.clone();
        batch.sent_at = now;
        batch.events = vec![answer];
        assert_eq!(self.feed.record_feedback(&self.p, &batch).await.unwrap().accepted, 1);
    }
}

fn card_ids(page: &FeedPage) -> Vec<&str> {
    page.items.iter().map(|item| item.card.id.as_str()).collect()
}

fn progress(page: &FeedPage) -> (u32, u32, u32) {
    let progress = page.progress.as_ref().unwrap();
    (progress.due, progress.new, progress.practice)
}

#[tokio::test]
async fn a_study_session_ends_and_brings_back_what_was_forgotten() {
    let study = Study::new(3).await;
    let first = study.page("study", None).await;
    assert_eq!(card_ids(&first), ["card-000", "card-001", "card-002"]);
    assert_eq!(progress(&first), (0, 0, 0));
    // 答案还没上传时不重复发同一张卡。
    let early = study.page("study", Some(&first)).await;
    assert!(early.items.is_empty());

    study.answer(&first, 0, true).await;
    study.answer(&first, 1, false).await;
    study.answer(&first, 2, true).await;
    // 没有别的可学时，忘记的卡片直接再出现一次。
    let again = study.page("study", Some(&early)).await;
    assert_eq!(card_ids(&again), ["card-001"]);
    assert_eq!(again.items[0].reason, FeedReason::Reinforce);
    assert!(study.page("study", Some(&again)).await.items.is_empty());
    study.answer(&again, 0, true).await;
    let done = study.page("study", None).await;
    assert!(done.items.is_empty());
    assert_eq!(progress(&done), (0, 0, 3));
    let next = done.progress.unwrap().next_due_at.unwrap();
    assert!(next > *study.time.lock().unwrap());

    // 继续练习时每张卡只出现一遍，并照常记为复习。
    let practice = study.page("practice", None).await;
    assert_eq!(card_ids(&practice).into_iter().collect::<HashSet<_>>().len(), 3);
    for index in 0..3 {
        study.answer(&practice, index, true).await;
    }
    assert!(study.page("practice", Some(&practice)).await.items.is_empty());
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap();
    assert_eq!(memory.reps, 2);
    let conflict = FeedQuery {
        mode: Some("study".into()),
        session_id: Some(practice.session_id),
        cursor: Some(practice.next_cursor),
        limit: Some(10),
        ..Default::default()
    };
    assert!(matches!(study.feed.next_page(&study.p, &conflict).await, Err(CoreError::Conflict(_))));
}

#[tokio::test]
async fn cards_handed_out_from_one_deck_do_not_use_up_the_limit_of_another() {
    let study = Study::new(6).await;
    let other = Deck { id: "other-deck".into(), card_count: 0, ..examples::sample_deck() };
    study.repo.insert_deck(&study.p.tenant_id, &other).await.unwrap();
    for i in 0..6 {
        let mut card = examples::sample_card();
        card.id = format!("other-{i}");
        card.deck_id = other.id.clone();
        study.repo.insert_card(&study.p.tenant_id, &card).await.unwrap();
    }
    set_daily_limit(&study.feed, &study.p, Some(4)).await;
    // 打开后没学就换到另一个卡组：今天仍能学满四张，一张不多。
    assert_eq!(study.page("study", None).await.items.len(), 4);
    let query = FeedQuery {
        mode: Some("study".into()),
        deck_id: Some(other.id.clone()),
        limit: Some(10),
        ..Default::default()
    };
    let page = study.feed.next_page(&study.p, &query).await.unwrap();
    assert_eq!(page.items.len(), 4);
    for index in 0..4 {
        study.answer(&page, index, true).await;
    }
    assert!(study.page("study", None).await.items.is_empty());
    assert_eq!(study.feed.learner_preferences(&study.p).await.unwrap().new_cards_today, Some(4));
}

#[tokio::test]
async fn late_answers_do_not_make_an_old_card_new_today() {
    let study = Study::new(2).await;
    let away = *study.time.lock().unwrap() - Duration::days(9);
    study.overdue(1, away).await;
    let page = study.page("study", None).await;
    let index = page.items.iter().position(|item| item.card.id == "card-000").unwrap();
    study.wait(Duration::minutes(1));
    study.answer(&page, index, true).await;
    // 另一台手机后来才传来的三次浏览，都早于刚才的复习，不再计入安排。
    let now = *study.time.lock().unwrap();
    let mut batch = examples::sample_feedback_batch();
    batch.session_id = page.session_id.clone();
    batch.sent_at = now;
    batch.events = (0..3)
        .map(|i| {
            let mut late = event("card-000", page.items[index].slot, 1_000, 1);
            late.event_id = format!("late-{i}");
            late.delivery_id = page.items[index].delivery_id.clone();
            late.shown_at = now - Duration::seconds(40 - i);
            late
        })
        .collect();
    let result = study.feed.record_feedback(&study.p, &batch).await.unwrap();
    assert_eq!(result.accepted, 3, "{result:?}");
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap();
    assert_eq!(memory.reps, 4);
    assert_eq!(study.feed.learner_preferences(&study.p).await.unwrap().new_cards_today, Some(0));
}

#[tokio::test]
async fn new_cards_held_back_by_the_daily_limit_are_next_tomorrow() {
    let study = Study::new(5).await;
    set_daily_limit(&study.feed, &study.p, Some(2)).await;
    let first = study.page("study", None).await;
    assert_eq!(first.items.len(), 2);
    study.answer(&first, 0, true).await;
    study.answer(&first, 1, true).await;
    let done = study.page("study", None).await;
    assert!(done.items.is_empty());
    // 学过的两张几天后才到期，剩下的新卡明天就能学。
    let next = done.progress.unwrap().next_due_at.unwrap();
    let now = *study.time.lock().unwrap();
    assert!(next > now && next <= now + Duration::days(1), "{next}");
    // 选了不学新卡时，不说明天有新卡。
    set_daily_limit(&study.feed, &study.p, Some(0)).await;
    let none = study.page("study", None).await.progress.unwrap().next_due_at.unwrap();
    assert!(none > next);
}

#[tokio::test]
async fn a_new_card_swiped_past_quickly_comes_back_the_next_day() {
    let study = Study::new(2).await;
    let quick = Duration::milliseconds(800);
    let memory = || async {
        study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap()
    };
    let first = study.page("study", None).await;
    study.view(&first, 0, true, quick).await;
    let due = *study.time.lock().unwrap() - quick + Duration::hours(16);
    study.answer(&first, 1, true).await;
    // 当天来回滑动不改变安排，也不算复习。
    study.view(&first, 0, true, quick).await;
    let skipped = memory().await;
    assert_eq!((skipped.reps, skipped.exposures, skipped.last_rating, skipped.due), (0, 2, None, Some(due)));
    let done = study.page("study", Some(&first)).await;
    assert!(done.items.is_empty());
    assert_eq!(progress(&done), (0, 0, 1));
    assert_eq!(done.progress.unwrap().next_due_at, Some(due));
    assert_eq!(study.feed.study_list(&study.p, crate::StudyDay::default()).await.unwrap().decks[0].new_cards, 0);

    let now = *study.time.lock().unwrap();
    study.wait(due - now);
    let next_day = study.page("study", None).await;
    assert_eq!(card_ids(&next_day), ["card-000"]);
    assert_eq!(next_day.items[0].reason, FeedReason::New);
    study.view(&next_day, 0, true, quick).await;
    let known = memory().await;
    assert_eq!((known.reps, known.last_rating), (1, Some(4)));
    assert!(known.due.unwrap() > *study.time.lock().unwrap() + Duration::days(7));
}

#[tokio::test]
async fn a_new_card_read_properly_after_a_quick_swipe_is_scheduled_at_once() {
    let study = Study::new(1).await;
    let page = study.page("study", None).await;
    study.view(&page, 0, true, Duration::milliseconds(800)).await;
    study.answer(&page, 0, true).await;
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap();
    assert_eq!((memory.reps, memory.last_rating), (1, Some(3)));
}

#[tokio::test]
async fn practice_shows_each_card_once_even_without_a_rating() {
    const CARDS: usize = 55;
    let study = Study::new(CARDS).await;
    let now = *study.time.lock().unwrap();
    for index in 0..CARDS {
        let memory = MemoryState {
            tenant_id: study.p.tenant_id.clone(),
            user_id: study.p.user_id.clone(),
            card_id: format!("card-{index:03}"),
            stability: 100.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(now - Duration::days(1)),
            due: Some(now + Duration::days(99)),
            starred: false,
            last_rating: Some(3),
        };
        study.repo.upsert_memory(&memory).await.unwrap();
    }
    let mut seen = Vec::new();
    let mut page = study.page("practice", None).await;
    while !page.items.is_empty() {
        assert!(seen.len() < CARDS, "practice repeats cards");
        seen.extend(card_ids(&page).into_iter().map(str::to_owned));
        for index in 0..page.items.len() {
            // 停留过久的浏览不评分，卡片的复习时间不变。
            study.answer_after(&page, index, true, 130).await;
        }
        page = study.page("practice", Some(&page)).await;
    }
    assert_eq!(seen.len(), CARDS);
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), CARDS);
}

#[tokio::test]
async fn unanswered_cards_never_repeat_in_a_long_session() {
    const CARDS: usize = 60;
    let study = Study::new(CARDS).await;
    let mut seen = Vec::new();
    let mut page = study.page("study", None).await;
    while !page.items.is_empty() {
        assert!(seen.len() < CARDS, "unanswered cards repeat");
        seen.extend(card_ids(&page).into_iter().map(str::to_owned));
        page = study.page("study", Some(&page)).await;
    }
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), CARDS);
}

#[tokio::test]
async fn forgotten_cards_rest_while_other_cards_remain() {
    let study = Study::new(12).await;
    let first = study.page("study", None).await;
    assert_eq!((first.items.len(), progress(&first)), (4, (0, 8, 0)));
    study.answer(&first, 0, false).await;
    for index in 1..4 {
        study.answer(&first, index, true).await;
    }
    let second = study.page("study", Some(&first)).await;
    assert!(!card_ids(&second).contains(&"card-000"));
    assert_eq!(progress(&second), (1, 4, 3));
    // 休息中的失误卡稍后还会出现，统计和学习清单也算上它。
    assert_eq!(study.feed.stats(&study.p).await.unwrap().due_cards, 1);
    assert_eq!(study.feed.study_list(&study.p, crate::StudyDay::default()).await.unwrap().decks[0].due_cards, 1);
    let upcoming = study.feed.learning_activity(&study.p, &Default::default()).await.unwrap().upcoming;
    assert_eq!(upcoming[0].count, 1);
    study.wait(Duration::minutes(10));
    let third = study.page("study", Some(&second)).await;
    assert_eq!(card_ids(&third)[0], "card-000");
    assert_eq!(third.items.len(), 5);
    // 半天后只看记忆模型的到期时间，旧的失误不会集中涌回。
    study.answer(&third, 0, false).await;
    study.wait(Duration::days(30));
    let later = study.page("study", None).await;
    assert_eq!(later.items.iter().filter(|item| item.reason == FeedReason::Due).count(), 4);
}

#[tokio::test]
async fn due_counts_follow_the_learners_own_target() {
    let study = Study::new(2).await;
    let first = study.page("study", None).await;
    study.answer(&first, 0, true).await;
    study.answer(&first, 1, true).await;
    study.wait(Duration::days(1));
    assert_eq!(study.feed.stats(&study.p).await.unwrap().due_cards, 0);
    let command = memoswish_protocol::RetentionCommand {
        expected_revision: study.feed.learner_preferences(&study.p).await.unwrap().revision,
        desired_retention: Some(Some(0.97)),
        ..Default::default()
    };
    study.feed.set_retention(&study.p, &command).await.unwrap();
    // 提高目标后，投放、统计、清单和未来到期给出同一个数。
    let page = study.page("study", None).await;
    assert_eq!(page.items.len(), 2);
    assert_eq!(study.feed.stats(&study.p).await.unwrap().due_cards, 2);
    assert_eq!(study.feed.study_list(&study.p, crate::StudyDay::default()).await.unwrap().decks[0].due_cards, 2);
    let upcoming = study.feed.learning_activity(&study.p, &Default::default()).await.unwrap().upcoming;
    assert_eq!(upcoming[0].count, 2);
}

#[tokio::test]
async fn the_next_review_time_follows_a_raised_target() {
    let study = Study::new(1).await;
    let first = study.page("study", None).await;
    study.answer(&first, 0, true).await;
    let scheduled = study.page("study", None).await.progress.unwrap().next_due_at.unwrap();
    let command = memoswish_protocol::RetentionCommand {
        expected_revision: study.feed.learner_preferences(&study.p).await.unwrap().revision,
        desired_retention: Some(Some(0.97)),
        ..Default::default()
    };
    study.feed.set_retention(&study.p, &command).await.unwrap();
    let raised = study.page("study", None).await.progress.unwrap().next_due_at.unwrap();
    assert!(raised < scheduled);
    let now = *study.time.lock().unwrap();
    study.wait(raised - now - Duration::seconds(1));
    assert!(study.page("study", None).await.items.is_empty());
    study.wait(Duration::seconds(1));
    assert_eq!(study.page("study", None).await.items.len(), 1);
}

#[tokio::test]
async fn a_fast_phone_clock_no_longer_loses_reviews() {
    use memoswish_core::repo::LearningDisposition::*;
    let study = Study::new(1).await;
    let page = study.page("study", None).await;
    let item = &page.items[0];
    let ahead = Duration::hours(3);
    let mut answer = event(&item.card.id, item.slot, 4_000, 1);
    answer.delivery_id = item.delivery_id.clone();
    answer.shown_at = test_now() + ahead - Duration::seconds(5);
    let mut batch = examples::sample_feedback_batch();
    batch.session_id = page.session_id.clone();
    batch.events = vec![answer.clone()];
    batch.sent_at = test_now() + ahead;
    assert_eq!(study.feed.record_feedback(&study.p, &batch).await.unwrap().accepted, 1);
    let provenance = exported_provenance(study.repo.as_ref(), &study.p, &item.card.id).await;
    let application = &provenance[0].1.application;
    assert_eq!(application.disposition, Scheduled);
    assert_eq!(application.effective_at, Some(test_now() - Duration::seconds(5)));
    // 晚于上传时间的记录没有依据可校正，仍不排期。
    answer.event_id = "beyond-upload".into();
    answer.shown_at = batch.sent_at + Duration::seconds(1);
    batch.events = vec![answer];
    study.feed.record_feedback(&study.p, &batch).await.unwrap();
    let provenance = exported_provenance(study.repo.as_ref(), &study.p, &item.card.id).await;
    assert_eq!(provenance.last().unwrap().1.application.disposition, FutureNotScheduled);
}

/// 以洛杉矶时区（冬季 UTC-8）学习的查询。
fn on_the_west_coast(mode: &str, request: &str) -> FeedQuery {
    FeedQuery {
        mode: Some(mode.into()),
        request_id: Some(request.into()),
        limit: Some(10),
        utc_offset_minutes: Some(-480),
        ..Default::default()
    }
}

#[tokio::test]
async fn cards_due_later_today_are_studied_together_and_stay_done() {
    let west = crate::StudyDay::new(Some(-480)).unwrap();
    let study = Study::new(3).await;
    // 当地 11 月 7 日早上 8 点。三张卡片昨天复习过，间隔一天，排定的时刻都在今天晚上。
    study.wait(Duration::hours(4));
    let now = *study.time.lock().unwrap();
    for index in 0..3 {
        let reviewed = now - Duration::hours(12);
        let memory = MemoryState {
            tenant_id: study.p.tenant_id.clone(),
            user_id: study.p.user_id.clone(),
            card_id: format!("card-{index:03}"),
            stability: 1.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(reviewed),
            due: Some(reviewed + Duration::days(1)),
            starred: false,
            last_rating: Some(3),
        };
        study.repo.upsert_memory(&memory).await.unwrap();
    }
    // 旧 App 不提供时区，仍精确到时刻。
    assert!(study.page("study", None).await.items.is_empty());
    assert_eq!(study.feed.stats(&study.p).await.unwrap().due_cards, 0);

    assert_eq!(study.feed.stats_for_deck(&study.p, None, west).await.unwrap().due_cards, 3);
    assert_eq!(study.feed.study_list(&study.p, west).await.unwrap().decks[0].due_cards, 3);
    let page = study.feed.next_page(&study.p, &on_the_west_coast("study", "morning")).await.unwrap();
    assert_eq!(page.items.len(), 3);
    assert!(page.items.iter().all(|item| item.reason == FeedReason::Due));
    for index in 0..3 {
        study.answer(&page, index, true).await;
    }
    // 隔了一个学习日，按一天计算，而不是不足 24 小时的 0 天。
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap();
    let expected = study
        .feed
        .fsrs
        .review(Some(Memory { stability: 1.0, difficulty: 5.0 }), 1.0, Rating::Good)
        .unwrap();
    assert!((memory.stability - expected.memory.stability).abs() < 1e-9);
    // 当天不再冒出新的到期卡片，下次复习从某个学习日的凌晨 4 点开始。
    for hours in [1, 6, 11] {
        study.wait(Duration::hours(hours) - Duration::hours(if hours == 1 { 0 } else { hours - 5 }));
        let later = study.feed.next_page(&study.p, &on_the_west_coast("study", &format!("later-{hours}"))).await.unwrap();
        assert!(later.items.is_empty());
        let next = later.progress.unwrap().next_due_at.unwrap();
        assert_eq!(next.format("%H:%M:%S").to_string(), "12:00:00");
    }
}

#[tokio::test]
async fn a_forgotten_card_answered_again_waits_until_tomorrow() {
    let study = Study::new(1).await;
    let page = study.feed.next_page(&study.p, &on_the_west_coast("study", "first")).await.unwrap();
    study.answer(&page, 0, false).await;
    let again = study.feed.next_page(&study.p, &on_the_west_coast("study", "again")).await.unwrap();
    assert_eq!(card_ids(&again), ["card-000"]);
    study.answer(&again, 0, true).await;
    // 稳定性不到一天，按时刻计算几小时后就会到期；按学习日则明天再见。
    let done = study.feed.next_page(&study.p, &on_the_west_coast("study", "done")).await.unwrap();
    assert!(done.items.is_empty());
    let tomorrow = done.progress.unwrap().next_due_at.unwrap();
    *study.time.lock().unwrap() = tomorrow;
    let next_day = study.feed.next_page(&study.p, &on_the_west_coast("study", "tomorrow")).await.unwrap();
    assert_eq!(card_ids(&next_day), ["card-000"]);
}

#[tokio::test]
async fn a_new_card_swiped_past_late_at_night_returns_the_next_morning() {
    let study = Study::new(1).await;
    // 当地 11 月 6 日 22 点划走，第二天早上 8 点就能见到，不必等满 16 小时。
    *study.time.lock().unwrap() = "2026-11-07T06:00:00Z".parse().unwrap();
    let page = study.feed.next_page(&study.p, &on_the_west_coast("study", "night")).await.unwrap();
    study.view(&page, 0, true, Duration::milliseconds(800)).await;
    let done = study.feed.next_page(&study.p, &on_the_west_coast("study", "done")).await.unwrap();
    assert!(done.items.is_empty());
    assert_eq!(done.progress.unwrap().next_due_at, Some("2026-11-07T12:00:00Z".parse().unwrap()));
    *study.time.lock().unwrap() = "2026-11-07T16:00:00Z".parse().unwrap();
    let morning = study.feed.next_page(&study.p, &on_the_west_coast("study", "morning")).await.unwrap();
    assert_eq!(card_ids(&morning), ["card-000"]);
    // 第二天再次快速划走，才算已经掌握。
    study.view(&morning, 0, true, Duration::milliseconds(800)).await;
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, "card-000").await.unwrap().unwrap();
    assert_eq!((memory.reps, memory.last_rating), (1, Some(4)));
}

#[tokio::test]
async fn a_long_read_counts_once_and_the_card_does_not_return() {
    let study = Study::new(1).await;
    let page = study.page("study", None).await;
    let item = &page.items[0];
    study.wait(Duration::seconds(200));
    let now = *study.time.lock().unwrap();
    let mut answer = event(&item.card.id, item.slot, 190_000, 6);
    answer.delivery_id = item.delivery_id.clone();
    answer.shown_at = now - Duration::seconds(191);
    answer.flipped = true;
    let mut batch = examples::sample_feedback_batch();
    batch.session_id = page.session_id.clone();
    batch.sent_at = now;
    batch.events = vec![answer];
    assert_eq!(study.feed.record_feedback(&study.p, &batch).await.unwrap().accepted, 1);
    let memory = study.repo.get_memory(&study.p.tenant_id, &study.p.user_id, &item.card.id).await.unwrap().unwrap();
    // 朗读自动循环不代表收藏。
    assert_eq!((memory.reps, memory.last_rating, memory.starred), (1, Some(3), false));
    assert!(study.page("study", Some(&page)).await.items.is_empty());
}

#[tokio::test]
async fn activity_without_an_offset_keeps_exact_due_times() {
    let study = Study::new(1).await;
    let evening = test_now().date_naive().and_hms_opt(23, 0, 0).unwrap().and_utc();
    study.wait(evening - test_now());
    let first = study.page("study", None).await;
    study.answer(&first, 0, true).await;
    // 旧客户端不提供时差，到期精确到时刻；晚上复习后，不足一天的零头落到下一天。
    let due = study.page("study", None).await.progress.unwrap().next_due_at.unwrap();
    let upcoming = study.feed.learning_activity(&study.p, &Default::default()).await.unwrap().upcoming;
    let planned: Vec<_> = upcoming.iter().filter(|day| day.count == 1).map(|day| day.date.clone()).collect();
    assert_eq!(planned, [due.date_naive().to_string()]);
    let whole_days = (due - evening).num_hours() as f64 / 24.0;
    assert_ne!((evening + Duration::days(whole_days.round() as i64)).date_naive(), due.date_naive());
}

#[tokio::test]
async fn a_backlog_comes_back_in_daily_portions_with_the_best_remembered_first() {
    let study = Study::new(40).await;
    // 离开 40 天：30 张到期，记得牢的程度各不相同，另有 10 张新卡。
    let away = test_now() - Duration::days(40);
    study.overdue(30, away).await;
    let next = async |after: Option<&FeedPage>, review_limit| {
        let query = FeedQuery {
            mode: Some("study".into()),
            session_id: after.map(|page| page.session_id.clone()),
            cursor: after.map(|page| page.next_cursor.clone()),
            limit: Some(10),
            review_limit,
            ..Default::default()
        };
        study.feed.next_page(&study.p, &query).await
    };
    // 不设名额时沿用原来的顺序：快忘光的先来，后面跟着新卡。
    let all = next(None, None).await.unwrap();
    assert_eq!(all.items[0].card.id, "card-000");
    let progress = all.progress.unwrap();
    assert_eq!((progress.due, progress.new, progress.later), (20, 10, None));
    assert_eq!(progress.last_review_at, Some(away));
    for limit in [0, 1001] {
        assert!(matches!(next(None, Some(limit)).await, Err(CoreError::Invalid(_))));
    }

    let first = next(None, Some(12)).await.unwrap();
    let expected: Vec<_> = (20..30).rev().map(|i| format!("card-{i:03}")).collect();
    assert_eq!(card_ids(&first), expected);
    let progress = first.progress.clone().unwrap();
    assert_eq!((progress.due, progress.new, progress.later), (2, 0, Some(18)));
    // 还没作答的卡片也占名额，续页不会多给。
    let second = next(Some(&first), Some(12)).await.unwrap();
    assert_eq!(card_ids(&second), ["card-019", "card-018"]);
    for index in 0..10 {
        study.answer(&first, index, index != 0).await;
    }
    study.answer(&second, 0, true).await;
    study.answer(&second, 1, true).await;
    // 没记住的卡片当天还会回来，不受名额限制。
    let again = next(Some(&second), Some(12)).await.unwrap();
    assert_eq!(card_ids(&again), ["card-029"]);
    study.answer(&again, 0, true).await;
    let done = next(Some(&again), Some(12)).await.unwrap();
    assert!(done.items.is_empty());
    let progress = done.progress.unwrap();
    assert_eq!((progress.due, progress.new, progress.later), (0, 0, Some(18)));
    // 名额次日凌晨 4 点重新开始，停在完成页的 App 据此知道何时重新取卡。
    let renewal = progress.next_due_at.unwrap();
    let now = *study.time.lock().unwrap();
    assert!(renewal > now && renewal - now <= Duration::days(1));
    assert_eq!(renewal.format("%H:%M:%S").to_string(), "04:00:00");
    // 当天再打开也不会重新给一份；想继续时调高名额即可。
    assert!(next(None, Some(12)).await.unwrap().items.is_empty());
    assert_eq!(next(None, Some(15)).await.unwrap().items.len(), 3);

    // 第二天接着来，积压清完后新卡才出现。
    study.wait(Duration::days(1));
    let mut page = next(None, Some(20)).await.unwrap();
    let mut introduced = 0;
    for _ in 0..12 {
        if page.items.is_empty() {
            break;
        }
        for index in 0..page.items.len() {
            introduced += usize::from(page.items[index].reason == FeedReason::New);
            study.answer(&page, index, true).await;
        }
        page = next(Some(&page), Some(20)).await.unwrap();
    }
    assert!(page.items.is_empty());
    assert_eq!(page.progress.unwrap().later, None);
    assert_eq!(introduced, 10);
}

#[tokio::test]
async fn relearning_a_card_does_not_open_another_place_in_the_daily_portion() {
    let study = Study::new(6).await;
    study.overdue(6, test_now() - Duration::days(40)).await;
    let next = async |request: &str| {
        let query = FeedQuery { review_limit: Some(2), ..on_the_west_coast("study", request) };
        study.feed.next_page(&study.p, &query).await.unwrap()
    };
    let first = next("first").await;
    assert_eq!(card_ids(&first), ["card-005", "card-004"]);
    study.answer(&first, 0, false).await;
    study.answer(&first, 1, true).await;
    let again = next("again").await;
    assert_eq!(card_ids(&again), ["card-005"]);
    // 重学的卡片还没作答时再取一次，名额仍然是满的。
    let query = FeedQuery {
        session_id: Some(again.session_id.clone()),
        cursor: Some(again.next_cursor.clone()),
        request_id: None,
        review_limit: Some(2),
        ..on_the_west_coast("study", "")
    };
    let more = study.feed.next_page(&study.p, &query).await.unwrap();
    assert!(more.items.is_empty(), "{:?}", card_ids(&more));
    assert_eq!(more.progress.unwrap().later, Some(4));
}

/// 往指定卡组加卡片，正反面各一行；`minute` 决定先后。
async fn add_cards(study: &Study, deck: &str, title: &str, minute: i64, faces: &[(String, String)]) {
    let deck = Deck { id: deck.into(), title: title.into(), card_count: 0, ..examples::sample_deck() };
    study.repo.insert_deck(&study.p.tenant_id, &deck).await.unwrap();
    for (i, (front, back)) in faces.iter().enumerate() {
        let mut card = examples::sample_card();
        card.id = format!("{}-{i:03}", deck.id);
        card.deck_id = deck.id.clone();
        card.front = CardFace { title: front.clone(), ..Default::default() };
        card.back = CardFace { title: back.clone(), ..Default::default() };
        card.created_at = test_now() + Duration::minutes(minute) + Duration::seconds(i as i64);
        study.repo.insert_card(&study.p.tenant_id, &card).await.unwrap();
    }
}

/// 一直学到没有卡片为止，按出现顺序返回标识。
async fn study_through(study: &Study) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut page = study.page("study", None).await;
    while !page.items.is_empty() {
        order.extend(card_ids(&page).into_iter().map(str::to_owned));
        for index in 0..page.items.len() {
            study.answer(&page, index, true).await;
        }
        page = study.page("study", Some(&page)).await;
    }
    order
}

#[tokio::test]
async fn both_directions_of_a_card_start_far_apart() {
    let study = Study::new(0).await;
    let faces: Vec<_> = (0..12)
        .flat_map(|i| [(format!("es{i}"), format!("en{i}")), (format!("en{i}"), format!("es{i}"))])
        .collect();
    add_cards(&study, "pairs", "Spanish", 0, &faces).await;
    set_daily_limit(&study.feed, &study.p, Some(8)).await;
    // 当天名额之内只学其中一个方向。
    let first = study_through(&study).await;
    assert_eq!(first, (0..8).map(|i| format!("pairs-{:03}", i * 2)).collect::<Vec<_>>());

    // 没有上限时全部都能学完，另一个方向排在所有正向之后。
    set_daily_limit(&study.feed, &study.p, None).await;
    let rest = study_through(&study).await;
    assert_eq!(rest.len(), 16);
    assert_eq!(rest[..4], ["pairs-016", "pairs-018", "pairs-020", "pairs-022"]);
    assert_eq!(rest.iter().collect::<HashSet<_>>().len(), 16);
}

#[tokio::test]
async fn new_cards_take_turns_between_a_few_decks_but_parts_stay_in_order() {
    let study = Study::new(0).await;
    let faces = |name: &str| (0..4).map(|i| (format!("{name} {i}"), format!("back {name} {i}"))).collect::<Vec<_>>();
    add_cards(&study, "a1", "Words (1/2)", 0, &faces("a1")).await;
    add_cards(&study, "a2", "Words (2/2)", 1, &faces("a2")).await;
    for (minute, deck) in [(2, "b"), (3, "c"), (4, "d")] {
        add_cards(&study, deck, deck, minute, &faces(deck)).await;
    }
    let order = study_through(&study).await;
    let decks: Vec<_> = order.iter().map(|id| id.split_once('-').unwrap().0).collect();
    // 三份内容轮流，第四份等前面的学完；分成两部分的清单先学完第一部分。
    assert_eq!(decks[..9], ["a1", "b", "c", "a1", "b", "c", "a1", "b", "c"]);
    let position = |deck: &str| decks.iter().position(|d| *d == deck).unwrap();
    assert!(position("d") >= 12, "{decks:?}");
    assert!(decks.iter().rposition(|d| *d == "a1").unwrap() < position("a2"));
    assert_eq!(order.iter().collect::<HashSet<_>>().len(), 20);
}

#[tokio::test]
async fn cards_left_over_from_yesterday_are_part_of_todays_new_cards() {
    let study = Study::new(10).await;
    set_daily_limit(&study.feed, &study.p, Some(3)).await;
    let today = async || study.feed.learner_preferences(&study.p).await.unwrap().new_cards_today;
    let page = study.page("study", None).await;
    assert_eq!((page.items.len(), progress(&page).1), (3, 0));
    study.answer(&page, 0, true).await;
    assert_eq!(today().await, Some(1));
    // 另开一次学习：已经发出还没学的两张仍能学，不再多给。
    let rest = study.page("study", None).await;
    assert_eq!(card_ids(&rest), card_ids(&page)[1..]);

    // 第二天只想学一张：昨天剩下的也占名额，不会叠加上去。
    study.wait(Duration::days(1));
    assert_eq!(set_daily_limit(&study.feed, &study.p, Some(1)).await.new_cards_today, Some(0));
    let next_day = study.page("study", None).await;
    assert_eq!((card_ids(&next_day), progress(&next_day).1), (card_ids(&page)[1..2].to_vec(), 0));
    study.answer(&next_day, 0, true).await;
    assert_eq!(today().await, Some(1));
    assert!(study.page("study", None).await.items.is_empty());
}

#[tokio::test]
async fn cards_learned_together_come_back_on_different_days() {
    let study = Study::new(24).await;
    let through = async |day: usize| {
        let mut studied = 0;
        for page in 0.. {
            let query = on_the_west_coast("study", &format!("{day}-{page}"));
            let page = study.feed.next_page(&study.p, &query).await.unwrap();
            if page.items.is_empty() {
                break;
            }
            for index in 0..page.items.len() {
                study.answer(&page, index, true).await;
            }
            studied += page.items.len();
        }
        studied
    };
    let mut days = Vec::new();
    for day in 0..24 {
        *study.time.lock().unwrap() = test_now() + Duration::days(day as i64);
        // 预告的数量与当天实际出现的一致，学完当天不再冒出新的到期卡片。
        let ask = LearningActivityQuery { days: Some(1), utc_offset_minutes: Some(-480), deck_id: None };
        let expected = study.feed.learning_activity(&study.p, &ask).await.unwrap().upcoming[0].count as usize;
        let studied = through(day).await;
        assert!(day == 0 || studied == expected, "day {day}: {studied} studied, {expected} expected");
        days.push(studied);
    }
    // 第一次复习分在两天，第二次分在更多天；以前每次都是 24 张一起回来。
    assert_eq!((days[0], days[1], days[2] + days[3]), (24, 0, 24), "{days:?}");
    assert!(days[2].max(days[3]) <= 18, "{days:?}");
    let second = &days[4..];
    assert_eq!(second.iter().sum::<usize>(), 24, "{days:?}");
    assert!(second.iter().filter(|count| **count > 0).count() >= 5, "{days:?}");
    assert!(second.iter().all(|count| *count <= 10), "{days:?}");
}

#[tokio::test]
async fn cards_forgotten_before_say_how_often() {
    let study = Study::new(1).await;
    let page = study.page("study", None).await;
    assert_eq!(page.items[0].lapses, None);
    study.answer(&page, 0, true).await;
    for times in 1..=2 {
        study.wait(Duration::days(30));
        let page = study.page("study", None).await;
        study.answer(&page, 0, false).await;
        let again = study.page("study", None).await;
        assert_eq!(again.items[0].lapses, Some(times));
        study.answer(&again, 0, true).await;
    }
}
