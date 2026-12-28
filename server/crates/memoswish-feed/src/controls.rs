//! 学习控制查询与命令经同一仓储边界复核授权。
use std::collections::HashMap;

use crate::engine::{awaits_review, is_postponed};
use crate::{FeedService, StudyDay};
use memoswish_core::{CoreResult, Principal};
use memoswish_protocol::*;
impl FeedService {
    pub async fn learner_preferences(&self, p: &Principal) -> CoreResult<LearnerPreferences> {
        let preferences = self.repo.learner_preferences(&p.tenant_id, p, self.cfg.desired_retention).await?;
        self.with_studied_today(p, preferences).await
    }
    pub async fn set_retention(&self, p: &Principal, command: &RetentionCommand) -> CoreResult<LearnerPreferences> {
        let preferences = self.repo.set_retention(&p.tenant_id, p, command, self.cfg.desired_retention).await?;
        self.with_studied_today(p, preferences).await
    }
    /// 存储层只知道今天发出了多少新卡；学习者关心的是今天学了多少。
    async fn with_studied_today(&self, p: &Principal, saved: LearnerPreferences) -> CoreResult<LearnerPreferences> {
        let studied = self.repo.new_cards_studied(&p.tenant_id, &p.user_id, self.now(), None).await?;
        Ok(LearnerPreferences { new_cards_today: Some(studied), ..saved })
    }
    pub async fn card_control(&self, p: &Principal, card: &str) -> CoreResult<LearnerCardControl> {
        self.repo.card_control(&p.tenant_id, p, card).await
    }
    pub async fn set_card_control(
        &self,
        p: &Principal,
        card: &str,
        command: &CardControlCommand,
    ) -> CoreResult<LearnerCardControl> {
        self.repo.set_card_control(&p.tenant_id, p, card, command).await
    }
    /// 本人的学习清单及各卡组现在可学的数量；计数口径与「全部」的投放一致。
    pub async fn study_list(&self, p: &Principal, day: StudyDay) -> CoreResult<StudyList> {
        let controls: HashMap<_, _> = self
            .repo
            .study_deck_controls(&p.tenant_id, p)
            .await?
            .into_iter()
            .map(|control| (control.deck_id.clone(), control))
            .collect();
        let now = self.now();
        let learner = self.for_learner(p).await?;
        let mut counts = HashMap::<String, (u32, u32, u32)>::new();
        self.repo
            .visit_feed_metadata(&p.tenant_id, &p.user_id, None, &mut |metadata| {
                // 按卡组计数时不看清单设置，移出的卡组仍显示它现在有多少可学。
                if !metadata.studyable(Some(&metadata.deck_id), now) {
                    return Ok(());
                }
                let (total, due, fresh) = counts.entry(metadata.deck_id).or_default();
                *total += 1;
                match &metadata.memory {
                    Some(memory) if memory.reps > 0 => {
                        *due += u32::from(awaits_review(memory, now, learner.scheduler(), day))
                    }
                    memory => *fresh += u32::from(!is_postponed(memory.as_ref(), now, day)),
                }
                Ok(())
            })
            .await?;
        let decks = self.repo.list_decks(&p.tenant_id).await?;
        Ok(StudyList {
            decks: decks
                .into_iter()
                .map(|deck| {
                    let (total_cards, due_cards, new_cards) = counts.get(&deck.id).copied().unwrap_or_default();
                    let control = controls.get(&deck.id);
                    StudyDeck {
                        in_study_list: control.is_none_or(|control| control.in_study_list),
                        revision: control.map_or(0, |control| control.revision),
                        deck_id: deck.id,
                        title: deck.title,
                        total_cards,
                        due_cards,
                        new_cards,
                    }
                })
                .collect(),
        })
    }
    pub async fn set_study_deck(
        &self,
        p: &Principal,
        deck: &str,
        command: &StudyDeckCommand,
    ) -> CoreResult<StudyDeckControl> {
        self.repo.set_study_deck(&p.tenant_id, p, deck, command).await
    }
    pub async fn hidden_cards(&self, p: &Principal, after: Option<&str>, limit: u32) -> CoreResult<HiddenCardsPage> {
        self.repo.hidden_cards(&p.tenant_id, p, after, limit).await
    }
}
