//! 社区发布使用独立的公开投影；源工作区修订只出现在本人提案中。

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PublicBlock {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 64))]
        lang: Option<String>,
        /// 卡面标题投影使用此字段，便于复制时与普通正文区分。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 64))]
        title_lang: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pronunciation_audio: Option<crate::AssetRef>,
    },
    Code {
        language: String,
        source: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        highlight_lines: Vec<u32>,
    },
    Math {
        latex: String,
        #[serde(default)]
        display: bool,
    },
    Quote {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 64))]
        lang: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pronunciation_audio: Option<crate::AssetRef>,
    },
    List {
        items: Vec<String>,
        #[serde(default)]
        ordered: bool,
    },
    Table {
        #[serde(default)]
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

impl PublicBlock {
    pub fn pronunciation_audio(&self) -> Option<&crate::AssetRef> {
        match self {
            Self::Text { pronunciation_audio, .. } | Self::Quote { pronunciation_audio, .. } => {
                pronunciation_audio.as_ref()
            }
            _ => None,
        }
    }

    pub fn pronunciation_audio_mut(&mut self) -> Option<&mut crate::AssetRef> {
        match self {
            Self::Text { pronunciation_audio, .. } | Self::Quote { pronunciation_audio, .. } => {
                pronunciation_audio.as_mut()
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum CommunityLicense {
    #[serde(rename = "CC-BY-SA-4.0")]
    CcBySa40,
}

/// 仅引用随实例提供的合成预设，发布时仍须检查再分发资格。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommunityBgmPreset {
    BgmCalmPad,
    BgmFocusPad,
    BgmUpbeatPulse,
    BgmEpicDrone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PublicationTarget {
    Publish {},
    Update { public_deck_id: String, expected_version: u32 },
}

/// 本人读取的提案动作允许附加说明字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PublicationTargetPreview {
    Publish {},
    Update { public_deck_id: String, expected_version: u32 },
}

impl From<PublicationTarget> for PublicationTargetPreview {
    fn from(target: PublicationTarget) -> Self {
        match target {
            PublicationTarget::Publish {} => Self::Publish {},
            PublicationTarget::Update { public_deck_id, expected_version } => {
                Self::Update { public_deck_id, expected_version }
            }
        }
    }
}

fn read_optional_preset<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<CommunityBgmPreset>, D::Error> {
    let wire = Option::<String>::deserialize(deserializer)?;
    Ok(wire.and_then(|value| {
        CommunityBgmPreset::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(value)).ok()
    }))
}

/// 服务端保存的规范提案的 SHA-256，小写十六进制。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDigest(
    #[serde(deserialize_with = "read_digest")]
    #[schemars(with = "String", regex(pattern = "^[0-9a-f]{64}$"))]
    String,
);

fn read_digest<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    SnapshotDigest::try_from(String::deserialize(deserializer)?)
        .map(|digest| digest.0)
        .map_err(serde::de::Error::custom)
}

impl TryFrom<String> for SnapshotDigest {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            Ok(Self(value))
        } else {
            Err("expected a lowercase SHA-256 digest")
        }
    }
}

impl SnapshotDigest {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicAuthor {
    pub public_author_id: String,
    pub pseudonym: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicAttribution {
    pub author: PublicAuthor,
    pub license: CommunityLicense,
    pub credits: String,
    pub sources: Vec<String>,
    pub rights_statement: String,
    pub modification_note: String,
    /// 复制时由来源实例填入的公开分享页；旧副本可能缺少该字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

/// 便携卡组独立保存所复制的公开版本和对应署名。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityDeckNotice {
    pub origin: CommunityFork,
    pub attribution: PublicAttribution,
}

/// 相同署名正文可用于多个来源版本，摘要只对正文计算。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityAttributionNotice {
    pub origins: Vec<CommunityFork>,
    pub attribution: PublicAttribution,
}

pub type CommunityNotices = std::collections::BTreeMap<String, CommunityAttributionNotice>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicCardSnapshot {
    pub front: Vec<PublicBlock>,
    pub back: Vec<PublicBlock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicDeckSnapshot {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "read_optional_preset")]
    #[schemars(with = "Option<String>")]
    pub bgm_preset_id: Option<CommunityBgmPreset>,
    pub cards: Vec<PublicCardSnapshot>,
    pub attribution: PublicAttribution,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicDeckSummary {
    pub public_deck_id: String,
    pub public_version: u32,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    pub author: PublicAuthor,
    pub card_count: u32,
    pub added_by_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_match: Option<PublicCatalogMatch>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicCatalogMatch {
    pub matching_card_count: u32,
    #[schemars(length(max = 3))]
    pub snippets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicDeckDetail {
    pub public_deck_id: String,
    pub public_version: u32,
    pub added_by_count: u64,
    pub snapshot: PublicDeckSnapshot,
}

/// 目录顺序（2.40）；省略时按卡组 ID，与之前相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CatalogSort {
    /// 加入学习的人多的在前。
    Popular,
    /// 最近发布或更新的在前。
    Newest,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicCatalogQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 120))]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    /// 带 `q` 搜索时忽略，结果仍按相关程度排列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<CatalogSort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublicCatalogPage {
    pub items: Vec<PublicDeckSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunitySourceCard {
    pub card_id: String,
    pub revision: u32,
    /// 明确选入公开背面的源卡标签。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    pub public_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityProposalRequest {
    pub target: PublicationTarget,
    pub source_deck_id: String,
    pub source_deck_revision: u32,
    pub cards: Vec<CommunitySourceCard>,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bgm_preset_id: Option<CommunityBgmPreset>,
    pub pseudonym: String,
    pub credits: String,
    pub sources: Vec<String>,
    pub rights_statement: String,
    pub modification_note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityProposalReceipt {
    pub proposal_id: String,
    pub snapshot_digest: SnapshotDigest,
    pub confirmation_url: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityProposalPreview {
    pub receipt: CommunityProposalReceipt,
    pub target: PublicationTargetPreview,
    pub snapshot: PublicDeckSnapshot,
    pub omitted_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityApproval {
    pub proposal_id: String,
    pub snapshot_digest: SnapshotDigest,
    pub license: CommunityLicense,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityUnpublish {
    pub public_deck_id: String,
    pub expected_version: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityFork {
    pub public_deck_id: String,
    pub public_version: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityForkReceipt {
    pub public_deck_id: String,
    pub public_version: u32,
    pub deck_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityForkUpdate {
    pub deck_id: String,
    pub public_deck_id: String,
    pub public_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityForkUpdateReceipt {
    pub deck_id: String,
    pub public_deck_id: String,
    pub public_version: u32,
    pub updated: u32,
    pub added: u32,
    pub archived: u32,
    pub kept_local: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityForkDiffQuery {
    pub deck_id: String,
    pub public_deck_id: String,
    pub public_version: u32,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommunityDiffKind {
    Added,
    Edited,
    Archived,
    KeptLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommunityDiffFieldName {
    Front,
    Back,
    Language,
    Tags,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityDiffExcerpt {
    pub text: String,
    pub code: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityDiffField {
    pub field: CommunityDiffFieldName,
    pub before: Vec<CommunityDiffExcerpt>,
    pub after: Vec<CommunityDiffExcerpt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityDiffEntry {
    pub kind: CommunityDiffKind,
    pub title: Option<String>,
    pub changes: Vec<CommunityDiffField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityForkDiff {
    pub from_version: u32,
    pub preview_token: String,
    pub added: u32,
    pub edited: u32,
    pub archived: u32,
    pub kept_local: u32,
    pub unchanged: u32,
    pub legacy_untracked: bool,
    pub entries: Vec<CommunityDiffEntry>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityOverlapDeck {
    pub deck_id: String,
    pub title: String,
    pub matching_cards: u32,
    pub same_lineage: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityForkOverlap {
    pub target_card_count: u32,
    pub decks: Vec<CommunityOverlapDeck>,
    pub scan_limited: bool,
    pub more_matches: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunitySubscription {
    pub public_deck_id: String,
    pub subscribed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityReport {
    pub public_deck_id: String,
    pub public_version: u32,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 500))]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityCardTarget {
    pub public_deck_id: String,
    pub public_version: u32,
    pub card_id: String,
}

impl CommunityCardTarget {
    pub fn card_id(index: usize) -> String {
        format!("card-{}", index + 1)
    }

    pub fn card_index(id: &str) -> Option<usize> {
        let ordinal = id.strip_prefix("card-")?;
        if ordinal.starts_with('0') || ordinal.is_empty() || !ordinal.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        ordinal.parse::<usize>().ok()?.checked_sub(1)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityCardReportGroup {
    pub target: CommunityCardTarget,
    pub snapshot: PublicCardSnapshot,
    pub categories: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityCardReportsPage {
    pub groups: Vec<CommunityCardReportGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityHide {
    pub public_deck_id: String,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityBlock {
    pub public_author_id: String,
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// 访客刷流 `GET v1/community/feed` 的查询参数。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnonymousCommunityFeedQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// 2.36 起可选：按主要语言（如 `en` 匹配 `en-US`）把该语言的卡组排在前面，其余卡组随后出现。
    /// 游标绑定所选语言，换语言须从头加载。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_community_language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunitySubscriptionEntry {
    pub deck: PublicDeckSummary,
    pub has_new_version: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunitySubscriptionsPage {
    pub items: Vec<CommunitySubscriptionEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// 本人从当前工作区公开的一个卡组，把工作区里的卡组对应到社区中的作品（2.41）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublishedDeck {
    pub source_deck_id: String,
    pub public_deck_id: String,
    pub public_version: u32,
    pub title: String,
    pub card_count: u32,
    pub added_by_count: u64,
    pub published_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityAuthorProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PublicAuthor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommunityAuthorProfileUpdate {
    pub pseudonym: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityHiddenDecksPage {
    pub public_deck_ids: Vec<String>,
    /// 仍在目录中的卡组标题，以公开卡组 ID 为键（2.37）。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub titles: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommunityBlockedAuthorsPage {
    pub public_author_ids: Vec<String>,
    /// 仍有公开卡组的作者笔名，以公开作者 ID 为键（2.37）。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pseudonyms: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
