//! 学习控制与 FSRS 记忆分离，调用必须显式指定租户并复核原凭据。
use crate::{CoreError, CoreResult, Principal};
use async_trait::async_trait;
use memoswish_protocol::*;

pub fn validate_retention(value: Option<f64>) -> CoreResult<()> {
    if value.is_some_and(|v| !v.is_finite() || !(0.50..=0.99).contains(&v)) {
        return Err(CoreError::invalid("retention must be finite and within [0.50, 0.99]"));
    }
    Ok(())
}

/// 每日新卡上限的最大值；更大的数字与不限没有实际区别。
pub const MAX_NEW_CARDS_PER_DAY: u32 = 1000;

pub fn validate_utc_offset(minutes: i32) -> CoreResult<()> {
    if !(-840..=840).contains(&minutes) {
        return Err(CoreError::invalid("UTC offset must be within [-840, 840] minutes"));
    }
    Ok(())
}

pub fn validate_daily_limit(command: &RetentionCommand) -> CoreResult<()> {
    if command.new_cards_per_day.flatten().is_some_and(|limit| limit > MAX_NEW_CARDS_PER_DAY) {
        return Err(CoreError::invalid("new cards per day must be within [0, 1000]"));
    }
    command.utc_offset_minutes.map_or(Ok(()), validate_utc_offset)
}

/// 凌晨 4 点换日，深夜学习仍算前一天。到期、每日名额、连续天数和统计都用这一条。
pub const DAY_STARTS_AT_MINUTES: i32 = 4 * 60;

/// 学习者本地学习日的序号，从 1970-01-01 起按天递增。
pub fn study_day(now_ms: i64, utc_offset_minutes: i64) -> i64 {
    (now_ms + (utc_offset_minutes - i64::from(DAY_STARTS_AT_MINUTES)) * 60_000).div_euclid(86_400_000)
}

#[async_trait]
pub trait LearningControlsRepo: Send + Sync {
    async fn learner_preferences(&self, tenant_id: &str, p: &Principal, default: f64)
    -> CoreResult<LearnerPreferences>;
    async fn set_retention(
        &self,
        tenant_id: &str,
        p: &Principal,
        command: &RetentionCommand,
        default: f64,
    ) -> CoreResult<LearnerPreferences>;
    async fn card_control(&self, tenant_id: &str, p: &Principal, card: &str) -> CoreResult<LearnerCardControl>;
    async fn set_card_control(
        &self,
        tenant_id: &str,
        p: &Principal,
        card: &str,
        command: &CardControlCommand,
    ) -> CoreResult<LearnerCardControl>;
    async fn hidden_cards(
        &self,
        tenant_id: &str,
        p: &Principal,
        after: Option<&str>,
        limit: u32,
    ) -> CoreResult<HiddenCardsPage>;
    /// 本人对各卡组的学习清单设置；没有记录的卡组在清单内，修订为 0。
    async fn study_deck_controls(&self, tenant_id: &str, p: &Principal) -> CoreResult<Vec<StudyDeckControl>>;
    async fn set_study_deck(
        &self,
        tenant_id: &str,
        p: &Principal,
        deck: &str,
        command: &StudyDeckCommand,
    ) -> CoreResult<StudyDeckControl>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn study_day_changes_at_four_in_the_learners_morning() {
        let four_utc = 20_446 * 86_400_000 + 4 * 3_600_000;
        assert_eq!(study_day(four_utc, 0), 20_446);
        assert_eq!(study_day(four_utc - 1, 0), 20_445);
        assert_eq!(study_day(four_utc, -1), 20_445);
        assert_eq!(study_day(four_utc, 24 * 60 - 1), 20_446);
        assert_eq!(study_day(-1, 0), -1);
    }

    #[test]
    fn daily_limit_and_offset_are_bounded() {
        let command = |limit, offset| RetentionCommand {
            new_cards_per_day: Some(limit),
            utc_offset_minutes: Some(offset),
            ..Default::default()
        };
        for valid in [command(None, 0), command(Some(0), -840), command(Some(1000), 840)] {
            validate_daily_limit(&valid).unwrap();
        }
        for invalid in [command(Some(1001), 0), command(Some(1), 841), command(Some(1), -841)] {
            assert!(validate_daily_limit(&invalid).is_err());
        }
    }
}
