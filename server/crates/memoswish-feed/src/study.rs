//! 有终点的学习队列：到期的先复习，再学新卡，最后回到刚才没记住的卡片。

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use memoswish_core::repo::{FeedCardMetadata, FeedIssuanceState, FeedSession};
use memoswish_core::{CoreError, CoreResult, Principal};
use memoswish_protocol::{Card, FeedItem, FeedPage, FeedQuery, FeedReason, StudyProgress};

use crate::FeedService;
use crate::candidates::{RankedPool, is_unseen};
use crate::engine::{due_at, is_due, is_postponed, needs_relearning, rests_until};

/// 没记住的卡片隔这么久再出现，与 FSRS 和 Anki 默认的重学步长一致。
const RELEARN_AFTER_MINUTES: i64 = 10;
/// 与发页事务的限制相同。
const NEW_PER_PAGE: usize = 4;
/// 同时开始学的新内容最多这么多份，其余的等前面的学完。
const NEW_SOURCES: usize = 3;
/// 每个卡组备选的新卡数，要跳得过当天已经学过另一面的卡片。
const NEW_POOL: usize = 64;
/// 只和当天最近学过的这么多张比较。
const SEEN_TODAY: usize = 300;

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
    /// 已发出、还没收到答案的新卡，占用当天的新卡名额。
    new_waiting: usize,
    /// 今天已经复习过、或已发出待作答的到期卡片，都占用当天的复习名额。
    reviewed_today: usize,
}

/// 新卡从哪里取，和当天已经学过哪些。
#[derive(Default)]
struct Fresh {
    /// 按卡组分开的备选新卡。
    decks: BTreeMap<String, RankedPool>,
    /// 当天在各卡组已经开始学的新卡数。
    started_today: HashMap<String, usize>,
    /// 当天学过或已发出的卡片。
    seen: Vec<(DateTime<Utc>, String)>,
}

/// 一份大清单分几部分导入时，各部分按顺序学，算同一份内容。
fn source_title(title: &str) -> &str {
    let whole = title.trim_end();
    let Some((name, part)) = whole.strip_suffix(')').and_then(|rest| rest.rsplit_once(" (")) else { return whole };
    let numbered =
        !part.is_empty() && part.split('/').count() <= 2 && part.split('/').all(|n| n.parse::<u32>().is_ok());
    if numbered { name.trim_end() } else { whole }
}

/// 同一卡组里正反面对调的两张卡片。
fn mirrored(a: &Card, b: &Card) -> bool {
    a.deck_id == b.deck_id
        && a.front.title == b.back.title
        && a.back.title == b.front.title
        && !(a.front.title.is_empty() && a.back.title.is_empty())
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
        state: &FeedIssuanceState,
        now: DateTime<Utc>,
    ) -> CoreResult<(FeedPage, FeedSession)> {
        let mut session = state.session.clone();
        let limit = q.limit.unwrap_or(self.config().default_page).clamp(1, self.config().max_page) as usize;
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
        let mut unseen = Fresh::default();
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
                let last = studied.and_then(|memory| memory.last_review).filter(|at| self.day().same(*at, now));
                if last.is_some() || waiting {
                    unseen.seen.push((last.unwrap_or(now), card.card_id.clone()));
                    if studied.is_none_or(|memory| memory.reps == 1) {
                        *unseen.started_today.entry(card.deck_id.clone()).or_default() += 1;
                    }
                }
                let outstanding =
                    waiting && studied.is_some_and(|memory| is_due(memory, now, self.scheduler(), self.day()));
                totals.reviewed_today += usize::from(reviewed_today || outstanding);
                if waiting {
                    totals.new_waiting += usize::from(studied.is_none());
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
                        unseen.decks.entry(card.deck_id.clone()).or_default().offer(&card, 0.0, epoch, NEW_POOL);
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

        let mut held_back = false;
        if let Some(limit) = state.new_cards_per_day {
            // 名额按今天第一次学的卡片算：以前发出却没学的不会叠加到今天，换个卡组学时也不占掉名额。
            let studied =
                self.repo().new_cards_studied(&p.tenant_id, &p.user_id, now, q.utc_offset_minutes).await? as usize;
            let left = (limit as usize).saturating_sub(studied + totals.new_waiting);
            held_back = limit > 0 && totals.started + totals.unseen > left;
            totals.started = totals.started.min(left);
            totals.unseen = totals.unseen.min(left - totals.started);
        }
        let reviews_left = review_limit.map_or(usize::MAX, |limit| limit.saturating_sub(totals.reviewed_today));
        let later = totals.due.saturating_sub(reviews_left);
        if later > 0 {
            // 积压清完之前不再加新卡，否则每天都会多出一批要复习的。
            totals.due = reviews_left;
            totals.started = 0;
            totals.unseen = 0;
            due = easiest;
            started = RankedPool::default();
            unseen.decks.clear();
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
            let started: Vec<_> = started.into_metadata().into_iter().take(room.min(totals.started)).collect();
            let fresh = self.pick_fresh(p, deck, unseen, &started, (room - started.len()).min(totals.unseen)).await?;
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
                retrievability: metadata.memory.as_ref().map(|memory| self.retrievability(memory, now) as f32),
                lapses: metadata.memory.map(|memory| memory.lapses).filter(|lapses| *lapses > 0),
                card,
                community_report_target: None,
            });
            session.next_slot += 1;
        }
        // 留到以后的复习和被每日上限挡住的新卡，在名额重新开始时就能学，早于其余卡片的到期时间。
        let deferred = (later > 0 || held_back).then(|| self.day().renewal(now)).flatten();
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

    /// 几份内容轮流开始，正反两面对调的两张尽量不在同一天第一次出现；没有别的可学时才照样给出。
    async fn pick_fresh(
        &self,
        p: &Principal,
        deck: Option<&str>,
        mut fresh: Fresh,
        started: &[FeedCardMetadata],
        room: usize,
    ) -> CoreResult<Vec<FeedCardMetadata>> {
        if room == 0 || fresh.decks.is_empty() {
            return Ok(Vec::new());
        }
        let titles = self.repo().deck_titles(&p.tenant_id).await?;
        let source =
            |deck: &str| titles.get(deck).map_or_else(|| deck.to_owned(), |title| source_title(title).to_owned());
        let order = |card: &FeedCardMetadata| (card.created_at, card.card_id.clone());
        let mut sources: HashMap<String, Vec<FeedCardMetadata>> = HashMap::new();
        for (deck, pool) in std::mem::take(&mut fresh.decks) {
            sources.entry(source(&deck)).or_default().extend(pool.into_metadata());
        }
        let mut sources: Vec<_> = sources.into_iter().collect();
        for (_, cards) in &mut sources {
            cards.sort_by_key(order);
            cards.truncate(NEW_POOL);
        }
        sources.sort_by_key(|(_, cards)| cards.first().map(order));
        sources.truncate(NEW_SOURCES);

        fresh.seen.sort_unstable_by(|a, b| b.cmp(a));
        fresh.seen.truncate(SEEN_TODAY);
        let ids: Vec<_> =
            fresh.seen.into_iter().map(|(_, id)| id).chain(started.iter().map(|card| card.card_id.clone())).collect();
        let mut seen = self.repo().hydrate_feed_cards(&p.tenant_id, deck, &ids).await?;
        let ids: Vec<_> = sources.iter().flat_map(|(_, cards)| cards.iter().map(|card| card.card_id.clone())).collect();
        let mut faces: HashMap<String, Card> = self
            .repo()
            .hydrate_feed_cards(&p.tenant_id, deck, &ids)
            .await?
            .into_iter()
            .map(|card| (card.id.clone(), card))
            .collect();

        let mut taken: Vec<usize> = sources
            .iter()
            .map(|(name, _)| {
                fresh.started_today.iter().filter(|(deck, _)| source(deck) == *name).map(|(_, count)| count).sum()
            })
            .collect();
        let mut queues: Vec<_> =
            sources.into_iter().map(|(_, cards)| std::collections::VecDeque::from(cards)).collect();
        let mut picked = Vec::new();
        let mut later = Vec::new();
        while picked.len() < room {
            let Some(next) = (0..queues.len()).filter(|i| !queues[*i].is_empty()).min_by_key(|i| taken[*i]) else {
                break;
            };
            let Some(card) = queues[next].pop_front() else { break };
            let Some(face) = faces.remove(&card.card_id) else { continue };
            if seen.iter().any(|other| mirrored(&face, other)) {
                later.push(card);
                continue;
            }
            taken[next] += 1;
            seen.push(face);
            picked.push(card);
        }
        let missing = room - picked.len();
        picked.extend(later.into_iter().take(missing));
        Ok(picked)
    }
}

#[cfg(test)]
mod tests {
    use super::source_title;

    #[test]
    fn numbered_parts_share_a_source() {
        for (title, source) in [
            ("Spanish (2/20)", "Spanish"),
            ("Spanish (3)", "Spanish"),
            ("Spanish", "Spanish"),
            ("Spanish (verbs)", "Spanish (verbs)"),
            ("Spanish (1/2/3)", "Spanish (1/2/3)"),
            ("()", "()"),
        ] {
            assert_eq!(source_title(title), source);
        }
    }
}
