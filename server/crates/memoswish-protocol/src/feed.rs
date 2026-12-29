//! 无限信息流分页与预加载清单。

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::card::{AssetRef, Card};
use crate::{CommunityCardTarget, PublicDeckSnapshot};

/// 某张卡进入信息流的原因（可变奖赏机制的可观测性）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedReason {
    /// FSRS 判定到期需要复习。
    Due,
    /// 从未学习过的新卡。
    New,
    /// 用户标记的重点卡（双击 / 多次循环）强化。
    Reinforce,
    /// 可变奖赏：随机插入的“惊喜”卡（高把握的快速胜利或久违的收藏）。
    Surprise,
}

/// 信息流中的一项。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FeedItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// 会话内全局递增的位置序号，客户端埋点必须回传。
    pub slot: u64,
    pub reason: FeedReason,
    pub card: Card,
    /// 当前投递修订经服务端副本映射核验后的逐卡报告目标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community_report_target: Option<CommunityCardTarget>,
    /// 用户对此卡当前的记忆可提取率估计（0~1），新卡为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrievability: Option<f32>,
    /// 学过以后没记住的次数，从没有过时省略（2.45）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapses: Option<u32>,
}

/// 预加载条目：客户端应提前下载并解码的资产。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PrefetchEntry {
    pub slot: u64,
    pub card_id: String,
    /// 0 为最高优先级（紧邻当前卡）。
    pub priority: u8,
    pub assets: Vec<AssetRef>,
}

/// 预加载清单（Pre-fetch Manifest）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PrefetchManifest {
    /// 建议在内存中保留的“当前卡之前”的卡片数。
    pub window_before: u8,
    /// 建议提前加载的“当前卡之后”的卡片数。
    pub window_after: u8,
    pub entries: Vec<PrefetchEntry>,
    /// 资产 URL 的有效期（签名 URL 场景）；本地存储时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

/// `GET /v1/feed` 返回的一页信息流。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FeedPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    pub session_id: String,
    pub items: Vec<FeedItem>,
    /// 下一页游标（不透明字符串）。
    pub next_cursor: String,
    pub prefetch: PrefetchManifest,
    pub generated_at: DateTime<Utc>,
    /// 本页之后还有多少可学，只在 study 与 practice 模式返回（2.39）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<StudyProgress>,
}

/// 学习进度（2.39）。不含本页的卡片，也不含已发出但尚未收到反馈的卡片。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StudyProgress {
    /// 到期的卡片，包括刚才没记住、稍后会再出现的卡片。
    pub due: u32,
    /// 今天还能学的新卡，已按每日上限计算。
    pub new: u32,
    /// 尚未到期、可以用 practice 模式多练的卡片。
    pub practice: u32,
    /// 最早什么时候又有卡片可学：其余卡片的到期时间，或每日名额重新开始的时刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<DateTime<Utc>>,
    /// 超出 review_limit、留到以后的到期卡片；不为空时今天也不给新卡（2.43）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<u32>,
    /// 最近一次复习的时间，从没学过时省略（2.43）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_review_at: Option<DateTime<Utc>>,
}

/// `GET /v1/feed` 查询参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct FeedQuery {
    /// 仅显式为真时允许返回带标签的混排页。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_community: Option<bool>,
    /// 混排中新发现的卡组优先采用此界面语言。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_community_language: Option<String>,
    /// preview 返回不可学习的预览页，缺省为普通学习页。study 只含本人的卡片，到期的先学，2.39 起学完返回空页；practice 把未到期的卡片各练一遍（2.39）；两者不能与 include_community 同时使用（2.38）。discover 只浏览社区卡片，须与 include_community 同时使用，不投放本人的卡片，也不产生复习（2.38）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 客户端会话 ID；为空时服务端新建会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 首次请求的客户端身份；重试保持原值，与 session_id/cursor 互斥。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// 上一页返回的 `next_cursor`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// 每页数量，默认 10，最大 50。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// 仅从指定卡组取卡。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deck_id: Option<String>,
    /// 学习者所在时区相对 UTC 的分钟数，-840–840。提供后按学习日安排到期，凌晨 4 点换日；缺省时精确到时刻（2.40）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_minutes: Option<i32>,
    /// study 模式每个学习日最多复习多少张到期的卡片，1–1000，今天已复习的计算在内。到期的更多时先给还记得比较牢的，新卡等积压清完再学（2.43）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_limit: Option<u32>,
}

impl FeedQuery {
    /// 只浏览社区，不投放学习卡。
    pub fn is_discover(&self) -> bool {
        self.mode.as_deref() == Some("discover")
    }

    /// 只学本人的卡片，学完即止。
    pub fn is_study(&self) -> bool {
        self.mode.as_deref() == Some("study") || self.is_practice()
    }

    /// 提前练习尚未到期的卡片。
    pub fn is_practice(&self) -> bool {
        self.mode.as_deref() == Some("practice")
    }

    /// 新式会话：到期优先，续页须带 cursor，反馈须带投递 ID。
    pub fn is_negotiated(&self) -> bool {
        self.include_community == Some(true) || self.is_study()
    }

    /// 工作区复习、旧客户端和账户本人选择均排除公开预览。
    pub fn allows_community_previews(&self, preferences: &crate::AccountFeedPreferences) -> bool {
        self.include_community == Some(true) && self.deck_id.is_none() && !preferences.only_own_knowledge
    }
}

/// 学习统计（`GET /v1/stats` 与 MCP `learning_stats`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LearningStats {
    pub total_cards: u32,
    pub seen_cards: u32,
    pub due_cards: u32,
    pub starred_cards: u32,
    /// 已学卡片的平均当前可提取率（0~1）。
    pub average_retrievability: f32,
    pub total_exposures: u64,
}

/// 某个本地日期的数量。`date` 形如 `2026-12-24`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DailyCount {
    pub date: String,
    pub count: u32,
}

/// 按学习者本地日期统计的学习动态（`GET /v1/stats/activity`，2.37）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LearningActivity {
    /// 学习者所在时区的今天。
    pub today: String,
    /// 连续学习天数。今天尚未复习时，按截至昨天的连续天数计算。
    pub streak_days: u32,
    /// 截至今天的逐日复习次数，从早到晚排列，没有复习的日期计为 0。
    pub reviews: Vec<DailyCount>,
    /// 从今天起逐日到期的卡片数，逾期卡片计入今天。
    pub upcoming: Vec<DailyCount>,
}

/// `GET /v1/stats/activity` 查询参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
pub struct LearningActivityQuery {
    /// 返回最近多少天的复习次数，1–366，默认 30。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    /// 学习者所在时区相对 UTC 的分钟数，-840–840，默认 0。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_minutes: Option<i32>,
    /// 仅统计指定卡组。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deck_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "item_kind", rename_all = "snake_case")]
pub enum MixedFeedItem {
    Learning(Box<FeedItem>),
    CommunityPreview(Box<CommunityPreview>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityPreview {
    pub public_deck_id: String,
    pub public_version: u32,
    pub card_index: u32,
    pub snapshot: PublicDeckSnapshot,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schemars(required)]
    pub delivery_id: (),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnonymousCommunityFeed {
    pub items: Vec<CommunityPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MixedFeedPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    pub session_id: String,
    pub items: Vec<MixedFeedItem>,
    pub next_cursor: String,
    pub prefetch: PrefetchManifest,
    pub generated_at: DateTime<Utc>,
}
