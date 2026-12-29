//! 无感行为信号解释：把一次卡片曝光的微交互翻译成 FSRS 评分与标星。

use memoswish_protocol::{ImplicitFeedback, SwipeDirection};
use serde::{Deserialize, Serialize};

use crate::fsrs::Rating;

/// 解释结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// `None` 表示该次曝光不更新记忆模型（例如挂机）。
    pub rating: Option<Rating>,
    /// 是否加入重点记忆库。
    pub star: bool,
}

/// 可调阈值。默认值用于隐式反馈评分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalPolicy {
    /// 快划阈值：低于此停留时长且上滑、未翻转 → Easy；没学过的卡片第一次快划不评分，隔天再出现。
    pub fast_swipe_ms: u32,
    /// 循环次数达到此值 → Hard + 标星；只用于解释 signals4 之前签发的投递。
    pub reinforce_loops: u32,
    /// 翻转且停留超过此值 → Hard；只用于解释 signals5 之前签发的投递。
    pub slow_flip_ms: u32,
    /// 停留超过此值且没有翻面、标记或查看要点时视为挂机，忽略。
    pub idle_ms: u32,
}

impl Default for SignalPolicy {
    fn default() -> Self {
        Self { fast_swipe_ms: 1_500, reinforce_loops: 2, slow_flip_ms: 8_000, idle_ms: 120_000 }
    }
}

impl SignalPolicy {
    /// 阈值按实际解释顺序排列，避免全部事件被误分类。
    pub fn validate(&self) -> memoswish_core::CoreResult<()> {
        if self.fast_swipe_ms == 0
            || self.fast_swipe_ms >= self.slow_flip_ms
            || self.slow_flip_ms >= self.idle_ms
            || self.reinforce_loops == 0
        {
            return Err(memoswish_core::CoreError::invalid("invalid feed signal thresholds"));
        }
        Ok(())
    }

    /// 解释单条埋点。规则按优先级依次匹配。
    ///
    /// 朗读会自动循环，听了几遍不代表记得费力，也不是收藏；翻面或查看要点后读得再久也算学过。
    /// 停留时长包括想答案和读答案，长短说明不了记得牢不牢：看过背面又没标记「没记住」就是记得。
    pub fn interpret(&self, e: &ImplicitFeedback) -> Outcome {
        let rating = if e.recall_failed {
            // 学习者明确表示没记住，优先于停留时长等推断。
            Some(Rating::Again)
        } else if e.long_pressed {
            // 打开要点求助：记得费力。
            Some(Rating::Hard)
        } else if e.flipped {
            Some(Rating::Good)
        } else if e.dwell_time_ms > self.idle_ms {
            None
        } else if e.dwell_time_ms < self.fast_swipe_ms && e.swipe_direction == SwipeDirection::Next {
            Some(Rating::Easy)
        } else {
            Some(Rating::Good)
        };
        Outcome { rating, star: e.double_tapped }
    }

    /// 按 signals4 解释升级前签发的投递：翻面后停留 8 秒以上记为 Hard。
    pub fn interpret_v4(&self, e: &ImplicitFeedback) -> Outcome {
        let rating = if e.recall_failed {
            Some(Rating::Again)
        } else if e.long_pressed || (e.flipped && e.dwell_time_ms >= self.slow_flip_ms) {
            Some(Rating::Hard)
        } else if e.dwell_time_ms > self.idle_ms {
            None
        } else if e.dwell_time_ms < self.fast_swipe_ms && e.swipe_direction == SwipeDirection::Next && !e.flipped {
            Some(Rating::Easy)
        } else {
            Some(Rating::Good)
        };
        Outcome { rating, star: e.double_tapped }
    }

    /// 按 signals2 和 signals3 解释升级前签发的投递：循环两遍记为 Hard 并收藏，停留过久不评分。
    pub fn interpret_v3(&self, e: &ImplicitFeedback) -> Outcome {
        let loops = if e.muted { 0 } else { e.loop_count };
        let star = e.double_tapped || loops >= self.reinforce_loops;
        let needed_effort =
            e.long_pressed || loops >= self.reinforce_loops || (e.flipped && e.dwell_time_ms >= self.slow_flip_ms);
        let rating = if e.recall_failed {
            // 学习者明确表示没记住，优先于停留时长等推断。
            Some(Rating::Again)
        } else if e.dwell_time_ms > self.idle_ms {
            None
        } else if needed_effort {
            // 查看要点、多次循环收听，或翻面后长时间停留：记得费力。
            Some(Rating::Hard)
        } else if e.dwell_time_ms < self.fast_swipe_ms && e.swipe_direction == SwipeDirection::Next && !e.flipped {
            Some(Rating::Easy)
        } else {
            Some(Rating::Good)
        };
        Outcome { rating, star }
    }

    /// 按 signals1 解释升级前签发的投递：长按仍判为 Again。
    pub fn interpret_v1(&self, e: &ImplicitFeedback) -> Outcome {
        let mut outcome = self.interpret_v3(e);
        if e.long_pressed && outcome.rating.is_some() {
            outcome.rating = Some(Rating::Again);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memoswish_protocol::examples::sample_feedback_batch;

    fn ev() -> ImplicitFeedback {
        let mut e = sample_feedback_batch().events[0].clone();
        e.dwell_time_ms = 4_000;
        e.loop_count = 1;
        e.flipped = false;
        e.double_tapped = false;
        e.long_pressed = false;
        e.recall_failed = false;
        e.muted = false;
        e.swipe_direction = SwipeDirection::Next;
        e
    }

    #[test]
    fn rules() {
        let p = SignalPolicy::default();
        assert_eq!(p.interpret(&ev()), Outcome { rating: Some(Rating::Good), star: false });

        let mut fast = ev();
        fast.dwell_time_ms = 900;
        assert_eq!(p.interpret(&fast).rating, Some(Rating::Easy));
        fast.swipe_direction = SwipeDirection::Previous;
        assert_eq!(p.interpret(&fast).rating, Some(Rating::Good));

        let mut looped = ev();
        looped.loop_count = 2;
        assert_eq!(p.interpret(&looped), Outcome { rating: Some(Rating::Good), star: false });
        assert_eq!(p.interpret_v3(&looped), Outcome { rating: Some(Rating::Hard), star: true });
        looped.muted = true;
        assert_eq!(p.interpret_v3(&looped), Outcome { rating: Some(Rating::Good), star: false });

        let mut help = ev();
        help.long_pressed = true;
        assert_eq!(p.interpret(&help).rating, Some(Rating::Hard));
        assert_eq!(p.interpret_v1(&help).rating, Some(Rating::Again));
        help.dwell_time_ms = 200_000;
        assert_eq!(p.interpret(&help).rating, Some(Rating::Hard));
        assert_eq!(p.interpret_v3(&help).rating, None);
        assert_eq!(p.interpret_v1(&help).rating, None);
        assert_eq!(p.interpret_v1(&ev()), p.interpret(&ev()));

        // 明确表示没记住时，无论停留多短、多久或怎样划走都记为 Again。
        for dwell in [300, 4_000, 200_000] {
            let mut failed = ev();
            failed.recall_failed = true;
            failed.dwell_time_ms = dwell;
            assert_eq!(p.interpret(&failed), Outcome { rating: Some(Rating::Again), star: false });
        }

        let mut liked = ev();
        liked.double_tapped = true;
        assert_eq!(p.interpret(&liked), Outcome { rating: Some(Rating::Good), star: true });

        let mut idle = ev();
        idle.dwell_time_ms = 200_000;
        assert_eq!(p.interpret(&idle).rating, None);

        let mut slow_flip = ev();
        slow_flip.flipped = true;
        slow_flip.dwell_time_ms = 9_000;
        // 想一想再翻面、慢慢读答案，都不说明没记牢。
        assert_eq!(p.interpret(&slow_flip).rating, Some(Rating::Good));
        assert_eq!(p.interpret_v4(&slow_flip).rating, Some(Rating::Hard));
        // 读完长解释仍算学过，卡片不会因此反复出现。
        slow_flip.dwell_time_ms = 200_000;
        assert_eq!(p.interpret(&slow_flip).rating, Some(Rating::Good));
        assert_eq!(p.interpret_v4(&slow_flip).rating, Some(Rating::Hard));
        assert_eq!(p.interpret_v3(&slow_flip).rating, None);
    }
}
