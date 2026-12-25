//! 卡组学习进度的读取与恢复，用于备份以及在两个服务端之间搬家。
use crate::{CoreError, CoreResult, Principal};
use async_trait::async_trait;
use memoswish_protocol::{DeckProgress, DeckProgressReceipt};

/// 一次恢复的卡片数上限，与内容包的卡片上限一致；更多的卡片分多次提交。
pub const MAX_PROGRESS_CARDS: usize = 500;

#[async_trait]
pub trait ProgressRepo: Send + Sync {
    /// 本人在这个卡组中的进度，没有进度的卡片省略。
    async fn deck_progress(&self, p: &Principal, deck: &str) -> CoreResult<DeckProgress>;
    /// 恢复进度。已在这里复习过的卡片保持不变，因此重复提交是安全的。
    async fn restore_deck_progress(
        &self,
        p: &Principal,
        deck: &str,
        progress: &DeckProgress,
    ) -> CoreResult<DeckProgressReceipt>;
}

/// 拒绝会让排期算法得出无意义结果的数值。
pub fn validate(progress: &DeckProgress, now: chrono::DateTime<chrono::Utc>) -> CoreResult<()> {
    if progress.cards.len() > MAX_PROGRESS_CARDS {
        return Err(CoreError::invalid("restore at most 500 cards at a time"));
    }
    let mut seen = std::collections::HashSet::new();
    for card in &progress.cards {
        // 可移植内容包用空字符串作第一张卡片的 ID，因此空 ID 有效。
        if !seen.insert(card.card_id.as_str()) {
            return Err(CoreError::invalid("progress needs one entry per card"));
        }
        let valid = if card.reps == 0 {
            card.last_review.is_none() && card.lapses == 0 && card.last_rating.is_none()
        } else {
            (0.0001..=36_500.0).contains(&card.stability)
                && (1.0..=10.0).contains(&card.difficulty)
                && card.lapses <= card.reps
                && card.last_rating.is_none_or(|rating| (1..=4).contains(&rating))
                && card.due.is_some()
                && card.last_review.is_some_and(|at| at <= now + chrono::Duration::days(1))
        };
        if !valid {
            return Err(CoreError::invalid("invalid card progress"));
        }
    }
    Ok(())
}
