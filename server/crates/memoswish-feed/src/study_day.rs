//! 学习者本地的学习日：到期按天计算，当天学完就不再冒出新的到期卡片。

use chrono::{DateTime, Utc};
use memoswish_core::learning_controls::{local_day, validate_utc_offset};
use memoswish_core::{CoreResult, repo::MemoryState};

/// 凌晨 4 点换日，深夜学习仍算前一天。
const DAY_STARTS_AT_MINUTES: i64 = 4 * 60;
const DAY_MS: i64 = 86_400_000;

/// 学习者相对 UTC 的分钟数；旧客户端不提供时，到期精确到时刻。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StudyDay(Option<i64>);

impl StudyDay {
    pub fn new(utc_offset_minutes: Option<i32>) -> CoreResult<Self> {
        utc_offset_minutes.map_or(Ok(()), validate_utc_offset)?;
        Ok(Self(utc_offset_minutes.map(i64::from)))
    }

    fn number(offset: i64, at: DateTime<Utc>) -> i64 {
        local_day(at.timestamp_millis(), offset - DAY_STARTS_AT_MINUTES)
    }

    fn start(offset: i64, day: i64) -> Option<DateTime<Utc>> {
        let minutes = DAY_STARTS_AT_MINUTES - offset;
        DateTime::from_timestamp_millis(day.checked_mul(DAY_MS)?.checked_add(minutes * 60_000)?)
    }

    /// 间隔取整到天且至少一天；不论几点复习，都从到期那天的开始算起。
    pub(crate) fn due(self, last_review: Option<DateTime<Utc>>, exact: DateTime<Utc>) -> DateTime<Utc> {
        let (Some(offset), Some(last)) = (self.0, last_review) else { return exact };
        let days = ((exact - last).num_milliseconds() as f64 / DAY_MS as f64).round().max(1.0);
        Self::start(offset, Self::number(offset, last).saturating_add(days as i64)).unwrap_or(exact)
    }

    /// 下一个学习日的开始。
    pub(crate) fn next(self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.0.and_then(|offset| Self::start(offset, Self::number(offset, at) + 1))
    }

    /// 每日名额重新开始的时刻；不知道时区时按 UTC 换日。
    pub(crate) fn renewal(self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let offset = self.0.unwrap_or(0);
        Self::start(offset, Self::number(offset, at) + 1)
    }

    /// 两个时刻是否在同一个学习日；不知道时区时按 UTC 换日。
    pub(crate) fn same(self, a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
        let offset = self.0.unwrap_or(0);
        Self::number(offset, a) == Self::number(offset, b)
    }

    /// 两次复习相隔的天数；同一个学习日内为 0，按短期记忆处理。
    pub(crate) fn elapsed(self, state: &MemoryState, reviewed_at: DateTime<Utc>) -> Option<f64> {
        let last = state.last_review.filter(|_| state.reps > 0)?;
        Some(match self.0 {
            Some(offset) => (Self::number(offset, reviewed_at) - Self::number(offset, last)).max(0) as f64,
            None => crate::engine::days_between(last, reviewed_at).max(0.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        value.parse::<DateTime<Utc>>().unwrap()
    }

    #[test]
    fn due_dates_follow_the_learners_day() {
        // 洛杉矶冬季，UTC-8；学习日从 UTC 12:00 开始。
        let day = StudyDay::new(Some(-480)).unwrap();
        for (reviewed, exact, due) in [
            // 早晚复习的同一间隔落在同一天，不因时刻不同差一天。
            ("2026-12-01T16:00:00Z", "2026-12-03T23:12:00Z", "2026-12-03T12:00:00Z"),
            ("2026-12-02T07:00:00Z", "2026-12-04T14:12:00Z", "2026-12-03T12:00:00Z"),
            // 当天复习过的卡片最早第二天再到期；凌晨 1 点仍算前一天。
            ("2026-12-01T16:00:00Z", "2026-12-01T21:00:00Z", "2026-12-02T12:00:00Z"),
            ("2026-12-02T09:00:00Z", "2026-12-02T14:00:00Z", "2026-12-02T12:00:00Z"),
        ] {
            assert_eq!(day.due(Some(at(reviewed)), at(exact)), at(due), "reviewed {reviewed}");
        }
        let exact = at("2026-12-03T23:12:00Z");
        assert_eq!(StudyDay::default().due(Some(at("2026-12-01T16:00:00Z")), exact), exact);
        assert_eq!(day.due(None, exact), exact);
        assert_eq!(day.next(at("2026-12-01T16:00:00Z")), Some(at("2026-12-02T12:00:00Z")));
        assert_eq!(StudyDay::default().next(exact), None);
        assert!(StudyDay::new(Some(841)).is_err());
    }

    #[test]
    fn elapsed_days_count_study_days() {
        let mut state = MemoryState {
            tenant_id: String::new(),
            user_id: String::new(),
            card_id: String::new(),
            stability: 1.0,
            difficulty: 5.0,
            reps: 1,
            lapses: 0,
            exposures: 1,
            last_review: Some(at("2026-12-02T06:00:00Z")),
            due: None,
            starred: false,
            last_rating: Some(3),
        };
        let day = StudyDay::new(Some(-480)).unwrap();
        // 晚上十点学，第二天早上八点复习：隔了一天，不是同一天的重复。
        assert_eq!(day.elapsed(&state, at("2026-12-02T16:00:00Z")), Some(1.0));
        assert_eq!(day.elapsed(&state, at("2026-12-02T11:59:00Z")), Some(0.0));
        assert!(StudyDay::default().elapsed(&state, at("2026-12-02T16:00:00Z")).unwrap() < 1.0);
        state.reps = 0;
        assert_eq!(day.elapsed(&state, at("2026-12-02T16:00:00Z")), None);
    }
}
