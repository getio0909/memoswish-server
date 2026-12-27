//! 把 Anki 的学习记录换算成本应用的进度：已经会的卡片接着原来的间隔复习，不必从头学。

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use memoswish_core::CoreResult;
use memoswish_protocol::CardProgress;
use serde::Deserialize;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use super::invalid;

/// 类型不符的列读成空值，这张卡片按新卡导入。
pub const CARDS: &str = "SELECT id, nid, did, odid, ord,
    CASE WHEN typeof(type) = 'integer' THEN type END AS type,
    CASE WHEN typeof(queue) = 'integer' THEN queue END AS queue,
    CASE WHEN typeof(due) = 'integer' THEN due END AS due,
    CASE WHEN typeof(odue) = 'integer' THEN odue END AS odue,
    CASE WHEN typeof(ivl) = 'integer' THEN ivl END AS ivl,
    CASE WHEN typeof(factor) = 'integer' THEN factor END AS factor,
    CASE WHEN typeof(reps) = 'integer' THEN reps END AS reps,
    CASE WHEN typeof(lapses) = 'integer' THEN lapses END AS lapses,
    CASE WHEN typeof(data) = 'text' AND length(CAST(data AS BLOB)) <= 4096 THEN data END AS data
    FROM main.cards NOT INDEXED LIMIT ?";

/// `cards.data` 里的 FSRS 记忆状态；没启用 FSRS 时没有 `s` 和 `d`。
#[derive(Debug, Default, Deserialize)]
struct Extra {
    s: Option<f64>,
    d: Option<f64>,
    lrt: Option<i64>,
}

#[derive(Debug, Default)]
pub struct Schedule {
    pub kind: i64,
    pub queue: i64,
    pub due: i64,
    pub ivl: i64,
    pub factor: i64,
    pub reps: i64,
    pub lapses: i64,
    pub data: String,
}

/// 集合的创建时间；复习卡的到期日按距它的天数保存。
pub async fn created(conn: &mut SqliteConnection) -> CoreResult<Option<DateTime<Utc>>> {
    // 旧测试包没有这一列时按没有学习记录处理。
    let Ok(row) =
        sqlx::query("SELECT CASE WHEN typeof(crt) = 'integer' THEN crt END AS crt FROM main.col NOT INDEXED LIMIT 1")
            .fetch_one(conn)
            .await
    else {
        return Ok(None);
    };
    Ok(row.try_get::<Option<i64>, _>("crt").map_err(invalid)?.and_then(|at| DateTime::from_timestamp(at, 0)))
}

/// 每张卡片最后一次作答的时间；手动改期不算作答。
pub async fn last_reviews(conn: &mut SqliteConnection) -> CoreResult<BTreeMap<i64, DateTime<Utc>>> {
    let rows = sqlx::query(
        "SELECT cid, max(id) AS at FROM main.revlog NOT INDEXED
         WHERE typeof(cid) = 'integer' AND typeof(id) = 'integer' AND typeof(ease) = 'integer' AND ease > 0 GROUP BY cid",
    )
    .fetch_all(conn)
    .await
    .map_err(invalid)?;
    let mut reviews = BTreeMap::new();
    for row in rows {
        let at: i64 = row.try_get("at").map_err(invalid)?;
        if let Some(at) = DateTime::from_timestamp_millis(at) {
            reviews.insert(row.try_get("cid").map_err(invalid)?, at);
        }
    }
    Ok(reviews)
}

impl Schedule {
    pub fn read(row: &SqliteRow) -> CoreResult<Self> {
        let number = |name| row.try_get::<Option<i64>, _>(name).map(Option::unwrap_or_default).map_err(invalid);
        let filtered = number("odid")? > 0;
        Ok(Self {
            kind: number("type")?,
            queue: number("queue")?,
            // 在筛选卡组里时，原来的到期日另存一列。
            due: if filtered { number("odue")? } else { number("due")? },
            ivl: number("ivl")?,
            factor: number("factor")?,
            reps: number("reps")?,
            lapses: number("lapses")?,
            data: row.try_get::<Option<String>, _>("data").map_err(invalid)?.unwrap_or_default(),
        })
    }

    /// 学过并且间隔至少一天的卡片才有进度；还在初学步骤里的按新卡重新开始。
    pub fn progress(
        &self,
        card: i64,
        created: DateTime<Utc>,
        reviewed: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<CardProgress> {
        let suspended = self.queue == -1;
        let card_id = source_id(card);
        let fresh = suspended.then(|| CardProgress { card_id: card_id.clone(), suspended, ..Default::default() });
        if !matches!(self.kind, 2 | 3) || !(1..=36_500).contains(&self.ivl) {
            return fresh;
        }
        let extra: Extra = serde_json::from_str(&self.data).unwrap_or_default();
        let days = Duration::days(self.ivl);
        // 到期日可能单独改过，和上次作答加间隔不一定相同。搬进较新的集合后，早就到期的卡片会得到负数。
        let saved = (self.kind == 2 && (-100_000..=100_000).contains(&self.due))
            .then(|| created.checked_add_signed(Duration::days(self.due)))
            .flatten();
        let Some(last_review) = extra
            .lrt
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .or(reviewed)
            .or_else(|| saved?.checked_sub_signed(days))
            .map(|at| at.min(now))
        else {
            return fresh;
        };
        // 没有 FSRS 状态时，Anki 的间隔就是记住九成时的间隔，与稳定性的定义一致；难度由易度折算，2.5 对应中等。
        let finite = |value: Option<f64>| value.filter(|value| value.is_finite());
        let stability = finite(extra.s).unwrap_or(self.ivl as f64).clamp(0.01, 36_500.0);
        let ease = if self.factor > 0 { self.factor as f64 / 1000.0 } else { 2.5 };
        let difficulty = finite(extra.d).unwrap_or(11.0 - (ease - 1.0) * 4.0).clamp(1.0, 10.0);
        // 手动设定到期日的卡片可能还没有作答次数。
        let reps = self.reps.clamp(1, 100_000) as u32;
        Some(CardProgress {
            card_id,
            stability,
            difficulty,
            reps,
            lapses: u32::try_from(self.lapses).unwrap_or(0).min(reps),
            exposures: reps,
            last_review: Some(last_review),
            due: saved.or_else(|| last_review.checked_add_signed(days)),
            // 正在重学的卡片刚忘记过。
            last_rating: (self.kind == 3).then_some(1),
            suspended,
            ..Default::default()
        })
    }
}

/// 导入卡片的来源标识，恢复进度时据此找到新卡片。
pub fn source_id(card: i64) -> String {
    format!("anki:{card}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        value.parse().unwrap()
    }

    #[test]
    fn intervals_carry_over_with_and_without_fsrs() {
        let created = at("2026-01-01T04:00:00Z");
        let now = at("2026-12-27T00:00:00Z");
        let card =
            Schedule { kind: 2, queue: 2, due: 330, ivl: 30, factor: 2500, reps: 7, lapses: 1, ..Default::default() };
        // 第 330 天到期、间隔 30 天，所以第 300 天复习过。
        let progress = card.progress(9, created, None, now).unwrap();
        assert_eq!(progress.card_id, "anki:9");
        assert_eq!((progress.stability, progress.difficulty, progress.reps, progress.lapses), (30.0, 5.0, 7, 1));
        assert_eq!(progress.last_review, Some(created + Duration::days(300)));
        assert_eq!(progress.due, Some(created + Duration::days(330)));
        let overdue = Schedule { due: -12, ivl: 30, kind: 2, queue: 2, ..Default::default() };
        assert_eq!(overdue.progress(9, created, None, now).unwrap().due, Some(created - Duration::days(12)));
        let damaged = Schedule { due: i64::MIN, ivl: 30, kind: 2, queue: 2, ..Default::default() };
        assert!(damaged.progress(9, created, None, now).is_none());
        // 作答记录比推算的准，FSRS 自己的时间又优先于记录。
        let answered = at("2026-10-01T08:00:00Z");
        let moved = card.progress(9, created, Some(answered), now).unwrap();
        assert_eq!((moved.last_review, moved.due), (Some(answered), Some(created + Duration::days(330))));
        // 正在重学的卡片存的是几分钟后的时刻，仍按间隔推算。
        let relearning = Schedule { kind: 3, queue: 1, due: 1_790_000_000, ivl: 4, reps: 9, ..Default::default() };
        let due = relearning.progress(9, created, Some(answered), now).unwrap().due;
        assert_eq!(due, Some(answered + Duration::days(4)));
        let fsrs = Schedule { data: r#"{"pos":3,"s":41.5,"d":6.25,"dr":0.9,"lrt":1790000000}"#.into(), ..card };
        let progress = fsrs.progress(9, created, Some(answered), now).unwrap();
        assert_eq!((progress.stability, progress.difficulty), (41.5, 6.25));
        assert_eq!(progress.last_review, DateTime::from_timestamp(1_790_000_000, 0));
        assert_eq!(progress.due, Some(created + Duration::days(330)));
        memoswish_core::progress::validate(
            &memoswish_protocol::DeckProgress { card_count: None, cards: vec![progress] },
            now,
        )
        .unwrap();
    }

    #[test]
    fn unlearned_and_damaged_schedules_start_as_new_cards() {
        let created = at("2026-01-01T04:00:00Z");
        let now = at("2026-12-27T00:00:00Z");
        let read = |card: Schedule| card.progress(1, created, None, now);
        assert_eq!(read(Schedule::default()), None);
        assert_eq!(read(Schedule { kind: 1, ivl: -600, reps: 1, ..Default::default() }), None);
        assert_eq!(read(Schedule { kind: 2, ivl: 1 << 40, reps: 1, ..Default::default() }), None);
        assert_eq!(read(Schedule { kind: 2, ivl: 5, reps: 1, due: i64::MAX, ..Default::default() }), None);
        // 暂停的卡片保持暂停，不论学没学过。
        let paused = read(Schedule { queue: -1, ..Default::default() }).unwrap();
        assert!(paused.suspended && paused.reps == 0);
        let odd = Schedule {
            kind: 3,
            ivl: 2,
            reps: 1,
            lapses: 9,
            factor: 99_000,
            data: r#"{"s":1e999,"d":-4,"lrt":99999999999}"#.into(),
            ..Default::default()
        };
        let odd = odd.progress(2, created, Some(now + Duration::days(9)), now).unwrap();
        assert_eq!((odd.last_review, odd.lapses, odd.last_rating), (Some(now), 1, Some(1)));
        memoswish_core::progress::validate(
            &memoswish_protocol::DeckProgress { card_count: None, cards: vec![paused, odd] },
            now,
        )
        .unwrap();
    }
}
