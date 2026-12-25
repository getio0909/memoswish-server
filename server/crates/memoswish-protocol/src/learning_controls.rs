//! 学习者控制命令使用显式修订，不提供反转或自动重放。
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LearnerPreferences {
    pub revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired_retention: Option<f64>,
    pub effective_retention: f64,
    /// 根据本人复习记录给出的建议保持率，仅供参考，不自动生效；复习记录不足时省略（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_retention: Option<f64>,
    /// 每天最多引入的新卡数；省略表示不限（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_cards_per_day: Option<u32>,
    /// 当天已经引入的新卡数，不限量时同样返回（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_cards_today: Option<u32>,
}
/// 学习偏好命令；沿用旧名，除保持率外还可设置每日新卡上限。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetentionCommand {
    pub expected_revision: i64,
    // 省略不修改，显式 null 重置，数值设置覆盖值。
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "retention_change")]
    #[schemars(with = "Option<f64>")]
    pub desired_retention: Option<Option<f64>>,
    // 省略不修改，显式 null 取消上限（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "daily_limit_change")]
    #[schemars(with = "Option<u32>")]
    pub new_cards_per_day: Option<Option<u32>>,
    /// 学习者所在时区相对 UTC 的分钟数，用于确定每日上限在何时重置（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_minutes: Option<i32>,
}

fn daily_limit_change<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Option<u32>>, D::Error> {
    Option::<u32>::deserialize(deserializer).map(Some)
}

fn retention_change<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(deserializer).map(Some)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardControlAction {
    Suspend,
    Bury,
    Resume,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardControlCommand {
    pub expected_revision: i64,
    pub action: CardControlAction,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LearnerCardControl {
    pub card_id: String,
    pub revision: i64,
    pub suspended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_until: Option<DateTime<Utc>>,
    /// 卡片的正面标题，只在隐藏清单中返回（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_title: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HiddenCardsPage {
    pub items: Vec<LearnerCardControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
}

/// 学习清单中的一个卡组（2.38）。计数只含已发布且未被本人隐藏的卡片。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StudyDeck {
    pub deck_id: String,
    pub title: String,
    /// 是否在学习清单内。移出后不再进入「全部」，记忆与复习历史保持不变。
    pub in_study_list: bool,
    pub revision: i64,
    pub total_cards: u32,
    /// 现在到期、可以复习的卡片数。
    pub due_cards: u32,
    /// 尚未学过的卡片数，不受每日新卡上限影响。
    pub new_cards: u32,
}

/// `GET /v1/learning/decks` 响应，按卡组创建时间排列（2.38）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StudyList {
    pub decks: Vec<StudyDeck>,
}

/// 把卡组加入或移出学习清单（2.38）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StudyDeckCommand {
    pub expected_revision: i64,
    pub in_study_list: bool,
}

/// 某个卡组当前的学习清单状态（2.38）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StudyDeckControl {
    pub deck_id: String,
    pub revision: i64,
    pub in_study_list: bool,
}
