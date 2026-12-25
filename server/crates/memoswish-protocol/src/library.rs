//! 个人资料库、显式收藏及真实接受历史。
use crate::{Card, LearnerCardControl};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FavoriteCommand {
    pub operation_id: String,
    pub desired_state: bool,
    pub expected_revision: u32,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FavoriteState {
    pub card_id: String,
    pub starred: bool,
    pub revision: u32,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LibraryQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LibraryEntry {
    pub card: Card,
    pub favorite: FavoriteState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<LearnerCardControl>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LibraryPage {
    pub items: Vec<LibraryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewHistoryEntry {
    pub event_id: String,
    pub card_id: String,
    /// 卡片当前的正面标题；卡片已删除时省略（2.37）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_title: Option<String>,
    pub received_at: DateTime<Utc>,
    // 未知旧记录保持未知，不从评分推断已调度。
    pub disposition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<u8>,
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<LearnerCardControl>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewHistoryPage {
    pub items: Vec<ReviewHistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackReceipt {
    pub event_id: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
}

/// 一张卡片的学习进度；复习过之后才有间隔、难度和日期（2.40）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CardProgress {
    /// 读取时是这里的卡片 ID；恢复时也可以是内容包里的 ID，导入后仍能找到同一张卡片。
    pub card_id: String,
    /// 读取时给出，是同一卡组不含归档卡片的可移植内容包中从 0 起的卡片序号；恢复时忽略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(default)]
    pub stability: f64,
    #[serde(default)]
    pub difficulty: f64,
    #[serde(default)]
    pub reps: u32,
    #[serde(default)]
    pub lapses: u32,
    #[serde(default)]
    pub exposures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_review: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rating: Option<u8>,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub suspended: bool,
}
/// 本人在一个卡组中的进度，没有进度的卡片省略（2.40）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckProgress {
    /// 读取时给出，是同一卡组不含归档卡片的可移植内容包中的卡片数；与内容包不一致说明两次读取之间有改动。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_count: Option<u32>,
    pub cards: Vec<CardProgress>,
}
/// 恢复结果；已在这里复习过或不在卡组中的卡片计入 `skipped`（2.40）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckProgressReceipt {
    pub restored: u32,
    pub skipped: u32,
}
