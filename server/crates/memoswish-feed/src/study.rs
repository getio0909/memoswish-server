//! 有终点的学习队列：到期的先复习，再学新卡，最后回到刚才没记住的卡片。

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use memoswish_core::repo::FeedSession;
use memoswish_core::{CoreError, CoreResult, Principal};
use memoswish_protocol::{Card, FeedItem, FeedPage, FeedQuery, FeedReason, StudyProgress};

use crate::FeedService;
use crate::candidates::{RankedPool, is_unseen};
use crate::engine::{due_at, is_due, is_postponed, needs_relearning, rests_until};

/// 没记住的卡片隔这么久再出现，与 FSRS 和 Anki 默认的重学步长一致。
const RELEARN_AFTER_MINUTES: i64 = 10;
/// 与发页事务的限制相同。
const NEW_PER_PAGE: usize = 4;

/// 本页之后各类卡片还剩多少；已发出但还没有反馈的卡片不计入。
#[derive(Default)]
struct Totals {
    due: usize,
    relearn: usize,
    started: usize,
    unseen: usize,
    practice: usize,
    next_due_at: Option<DateTime<Utc>>,
    last_review_at: Option<DateTime<Utc>>,
    /// 今天已经复习过、或已发出待作答的到期卡片，都占用当天的复习名额。
    reviewed_today: usize,
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl FeedService {
    /// `study` 学完到期和新卡后返回空页；`practice` 把未到期的卡片各练一遍。
    pub(crate) async fn study_page(
        &self,
        p: &Principal,
        q: &FeedQuery,
        mut session: FeedSession,
        new_card_allowance: Option<u32>,
        now: DateTime<Utc>,
    ) -> CoreResult<(FeedPage, FeedSession)> {
        let limit = q.limit.unwrap_or(self.config().default_page).clamp(1, self.config().max_page) as usize;
        let allowance = new_card_allowance.map_or(usize::MAX, |left| left as usize);
        let deck = q.deck_id.as_deref();
        let practising = q.is_practice();
        let started_at = session.created_at;
        // 反馈可能还在手机上，已发出的卡片在收到结果前不再出现。
        let waiting = self.repo().unanswered_cards(&session).await?;
        let epoch = DateTime::<Utc>::UNIX_EPOCH;
        let mut due = RankedPool::default();
        // 到期的比今天的名额多时，改从还记得比较牢的开始。
        let mut easiest = RankedPool::default();
        let review_limit = q.review_limit.filter(|_| !practising).map(|limit| limit as usize);
        let mut relearn = RankedPool::default();
        let mut resting = RankedPool::default();
        let mut started = RankedPool::default();
        let mut unseen = RankedPool::default();
        let mut practice = RankedPool::default();
        let mut totals = Totals::default();
        self.repo()
            .visit_feed_metadata(&p.tenant_id, &p.user_id, deck, &mut |card| {
                if !card.studyable(deck, now) {
                    return Ok(());
                }
                let studied = card.memory.as_ref().filter(|memory| memory.reps > 0);
                totals.last_review_at = totals.last_review_at.max(studied.and_then(|memory| memory.last_review));
                // 第一次学的卡片不算复习；同一张卡片当天只占一个名额，没记住再来一遍也一样。
                let again = studied.filter(|memory| memory.reps > 1).and_then(|memory| memory.last_review);
                let reviewed_today = again.is_some_and(|at| self.day().same(at, now));
                let waiting = waiting.contains(&card.card_id);
                let outstanding =
                    waiting && studied.is_some_and(|memory| is_due(memory, now, self.scheduler(), self.day()));
                totals.reviewed_today += usize::from(reviewed_today || outstanding);
                if waiting {
                    return Ok(());
                }
                if is_postponed(card.memory.as_ref(), now, self.day()) {
                    let due = card.memory.as_ref().and_then(|memory| rests_until(memory, self.day()));
                    totals.next_due_at = totals.next_due_at.into_iter().chain(due).min();
                    return Ok(());
                }
                let Some(memory) = card.memory.as_ref().filter(|memory| memory.reps > 0) else {
                    if is_unseen(&card) {
                        totals.unseen += 1;
                        unseen.offer(&card, 0.0, epoch, limit);
                    } else {
                        totals.started += 1;
                        started.offer(&card, 0.0, epoch, limit);
                    }
                    return Ok(());
                };
                let reviewed = memory.last_review.unwrap_or(epoch);
                if needs_relearning(memory, now) {
                    totals.relearn += 1;
                    let ready = now - reviewed >= Duration::minutes(RELEARN_AFTER_MINUTES);
                    let pool = if ready { &mut relearn } else { &mut resting };
                    pool.offer(&card, 0.0, reviewed, limit);
                } else if is_due(memory, now, self.scheduler(), self.day()) {
                    totals.due += 1;
                    let retrievability = self.retrievability(memory, now);
                    due.offer(&card, retrievability, epoch, limit);
                    if review_limit.is_some() {
                        easiest.offer(&card, -retrievability, epoch, limit);
                    }
                } else {
                    totals.next_due_at =
                        totals.next_due_at.into_iter().chain(due_at(memory, self.scheduler(), self.day())).min();
                    // 一次练习中每张卡只出现一遍。
                    if !practising || (reviewed < started_at && !session.recent_card_ids.contains(&card.card_id)) {
                        totals.practice += 1;
                        practice.offer(&card, self.retrievability(memory, now), epoch, limit);
                    }
                }
                Ok(())
            })
            .await?;

        totals.unseen = totals.unseen.min(allowance);
        let reviews_left = review_limit.map_or(usize::MAX, |limit| limit.saturating_sub(totals.reviewed_today));
        let later = totals.due.saturating_sub(reviews_left);
        if later > 0 {
            // 积压清完之前不再加新卡，否则每天都会多出一批要复习的。
            totals.due = reviews_left;
            totals.started = 0;
            totals.unseen = 0;
            due = easiest;
            started = RankedPool::default();
            unseen = RankedPool::default();
        }
        let mut picked = Vec::new();
        if practising {
            picked.extend(practice.into_metadata().into_iter().map(|card| (FeedReason::Reinforce, card)));
            totals.practice -= picked.len();
        } else {
            for (reason, pool, total) in
                [(FeedReason::Reinforce, relearn, &mut totals.relearn), (FeedReason::Due, due, &mut totals.due)]
            {
                let room = (limit - picked.len()).min(*total);
                let before = picked.len();
                picked.extend(pool.into_metadata().into_iter().take(room).map(|card| (reason, card)));
                *total -= picked.len() - before;
            }
            let room = (limit - picked.len()).min(NEW_PER_PAGE);
            let started: Vec<_> = started.into_metadata().into_iter().take(room).collect();
            let fresh: Vec<_> =
                unseen.into_metadata().into_iter().take((room - started.len()).min(allowance)).collect();
            totals.started -= started.len();
            totals.unseen -= fresh.len();
            picked.extend(started.into_iter().chain(fresh).map(|card| (FeedReason::New, card)));
            // 其余都学完后才提前拿出刚才没记住的卡片。
            if totals.due + totals.started + totals.unseen == 0 {
                let room = limit - picked.len();
                let before = picked.len();
                picked.extend(resting.into_metadata().into_iter().take(room).map(|card| (FeedReason::Reinforce, card)));
                totals.relearn -= picked.len() - before;
            }
        }

        let ids: Vec<_> = picked.iter().map(|(_, card)| card.card_id.clone()).collect();
        let mut cards: HashMap<String, Card> = self
            .repo()
            .hydrate_feed_cards(&p.tenant_id, deck, &ids)
            .await?
            .into_iter()
            .map(|card| (card.id.clone(), card))
            .collect();
        let mut items = Vec::with_capacity(picked.len());
        for (reason, metadata) in picked {
            let card = cards
                .remove(&metadata.card_id)
                .ok_or_else(|| CoreError::Unavailable("feed candidates changed; recompute".into()))?;
            session.recent_card_ids.push(card.id.clone());
            items.push(FeedItem {
                delivery_id: None,
                slot: session.next_slot,
                reason,
                retrievability: metadata.memory.map(|memory| self.retrievability(&memory, now) as f32),
                card,
                community_report_target: None,
            });
            session.next_slot += 1;
        }
        // 留到以后的卡片在名额重新开始时就能学，早于它们之外的下次到期。
        let deferred = (later > 0).then(|| self.day().renewal(now)).flatten();
        // 有终点的会话要记住出现过的全部卡片，才能认出还没收到答案的和练过的，不能只留最近几十张。
        session.updated_at = now;
        let mut page = self.feed_page(&session, items, now);
        page.progress = Some(StudyProgress {
            due: count(totals.due + totals.relearn),
            new: count(totals.started + totals.unseen),
            practice: count(totals.practice),
            next_due_at: totals.next_due_at.into_iter().chain(deferred).min(),
            later: (later > 0).then(|| count(later)),
            last_review_at: totals.last_review_at,
        });
        Ok((page, session))
    }
}
