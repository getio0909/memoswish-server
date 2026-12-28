//! 学习者本地的学习日：到期按天计算，当天学完就不再冒出新的到期卡片。

use chrono::{DateTime, Utc};
use memoswish_core::learning_controls::{DAY_STARTS_AT_MINUTES, study_day, validate_utc_offset};
use memoswish_core::{CoreResult, repo::MemoryState};

const DAY_MS: i64 = 86_400_000;

/// 间隔（天）在前后浮动的范围内按 `key` 选一天。范围与 Anki 相同：间隔越长，浮动的天数越多，比例越小。
///
/// 两天的间隔只会推后一天，否则第一次学的一整批总在同一天回来；一天的间隔不变。
fn spread(interval: f64, key: u64) -> i64 {
    let days = interval.round().max(1.0);
    let (first, last) = if days < 2.0 {
        (days, days)
    } else if days < 3.0 {
        (days, days + 1.0)
    } else {
        let part = |from: f64, to: f64, share: f64| (interval.min(to) - from).max(0.0) * share;
        let delta = 1.0 + part(2.5, 7.0, 0.15) + part(7.0, 20.0, 0.1) + part(20.0, f64::INFINITY, 0.05);
        ((interval - delta).round().max(2.0), (interval + delta).round())
    };
    let choices = (last - first) as u64 + 1;
    first as i64 + (key % choices) as i64
}

/// 学习者相对 UTC 的分钟数；旧客户端不提供时，到期精确到时刻。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StudyDay(Option<i64>);

impl StudyDay {
    pub fn new(utc_offset_minutes: Option<i32>) -> CoreResult<Self> {
        utc_offset_minutes.map_or(Ok(()), validate_utc_offset)?;
        Ok(Self(utc_offset_minutes.map(i64::from)))
    }

    fn number(offset: i64, at: DateTime<Utc>) -> i64 {
        study_day(at.timestamp_millis(), offset)
    }

    fn start(offset: i64, day: i64) -> Option<DateTime<Utc>> {
        let minutes = i64::from(DAY_STARTS_AT_MINUTES) - offset;
        DateTime::from_timestamp_millis(day.checked_mul(DAY_MS)?.checked_add(minutes * 60_000)?)
    }

    /// 间隔取整到天且至少一天；不论几点复习，都从到期那天的开始算起。
    ///
    /// 同一天学的卡片按 `key` 错开几天到期，不会一直挤在同一天。
    pub(crate) fn due(self, last_review: Option<DateTime<Utc>>, exact: DateTime<Utc>, key: u64) -> DateTime<Utc> {
        let (Some(offset), Some(last)) = (self.0, last_review) else { return exact };
        let days = spread((exact - last).num_milliseconds() as f64 / DAY_MS as f64, key);
        Self::start(offset, Self::number(offset, last).saturating_add(days)).unwrap_or(exact)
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
            assert_eq!(day.due(Some(at(reviewed)), at(exact), 0), at(due), "reviewed {reviewed}");
        }
        let exact = at("2026-12-03T23:12:00Z");
        assert_eq!(StudyDay::default().due(Some(at("2026-12-01T16:00:00Z")), exact, 1), exact);
        assert_eq!(day.due(None, exact, 1), exact);
        assert_eq!(day.next(at("2026-12-01T16:00:00Z")), Some(at("2026-12-02T12:00:00Z")));
        assert_eq!(StudyDay::default().next(exact), None);
        assert!(StudyDay::new(Some(841)).is_err());
    }

    #[test]
    fn longer_intervals_spread_over_more_days() {
        for (interval, first, last) in [
            (0.3, 1, 1),
            (1.4, 1, 1),
            (1.6, 2, 3),
            (2.3, 2, 3),
            (3.0, 2, 4),
            (11.0, 9, 13),
            (46.0, 42, 50),
            (163.0, 153, 173),
        ] {
            let days: std::collections::BTreeSet<_> = (0..1000).map(|key| spread(interval, key)).collect();
            assert_eq!(days, (first..=last).collect(), "interval {interval}");
        }
        // 异常长的间隔也不会溢出。
        assert!(spread(36_500.0, u64::MAX) > 30_000);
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
