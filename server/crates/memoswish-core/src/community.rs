//! 社区公开读取与私有写入边界；具体事务和路由由后续切片实现。
use async_trait::async_trait;
use memoswish_protocol::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{AccountPrincipal, CoreResult, Principal};

/// 可向发布者返回的固定错误，不含被拒绝的私有值。
pub const PRIVATE_ATTRIBUTION_MESSAGE: &str = "required public attribution contains private information";

pub const PROPOSAL_PSEUDONYM_MESSAGE: &str =
    "Ask the publisher to save a public pseudonym in the app and use that exact pseudonym in the proposal.";

pub const FORK_UPDATE_EXPORT_LIMIT_MESSAGE: &str =
    "This update would leave more than 500 non-archived cards. Move cards to split the deck, then retry the update.";

// 仅列出社区复制和 Anki 导入实际写入的键；属性名由用户自由定义。
pub fn is_system_card_attribute(key: &str) -> bool {
    matches!(key, "community_attribution" | "community_origin" | "anki")
}

/// 旧副本包只带卡片属性。仅对同一来源且正文或摘要一致的整组卡恢复卡组级署名。
pub fn legacy_deck_notice(cards: &[Card]) -> Option<CommunityDeckNotice> {
    let origin = cards.first()?.attributes.get("community_origin")?;
    let full = cards.iter().filter_map(|c| c.attributes.get("community_attribution")).find(|v| v.is_object())?;
    let notice = CommunityDeckNotice {
        origin: serde_json::from_value(origin.clone()).ok()?,
        attribution: serde_json::from_value(full.clone()).ok()?,
    };
    let digest = crate::ids::sha256_hex(&serde_json::to_vec(&notice.attribution).ok()?);
    cards
        .iter()
        .all(|c| {
            c.attributes.get("community_origin") == Some(origin)
                && c.attributes.get("community_attribution").is_some_and(|v| v == full || v.as_str() == Some(&digest))
        })
        .then_some(notice)
}

/// 旧读取器从卡片属性取署名。导出时为同一来源保留一份正文，不改写存储修订或不匹配的摘要。
pub fn export_deck_notice(notice: Option<&CommunityDeckNotice>, cards: &mut [Card]) -> CoreResult<()> {
    let Some(notice) = notice else { return Ok(()) };
    let digest = attribution_digest(&notice.attribution)?;
    export_credit_carrier(&notice.origin, &notice.attribution, &digest, cards)
}

fn export_credit_carrier(
    origin: &CommunityFork,
    attribution: &PublicAttribution,
    digest: &str,
    cards: &mut [Card],
) -> CoreResult<()> {
    let origin = serde_json::to_value(origin).map_err(crate::CoreError::internal)?;
    let full = serde_json::to_value(attribution).map_err(crate::CoreError::internal)?;
    let references = cards
        .iter_mut()
        .filter(|c| c.attributes.get("community_origin") == Some(&origin))
        .filter_map(|c| c.attributes.get_mut("community_attribution"));
    let mut carrier = None;
    for value in references {
        if value == &full {
            return Ok(());
        }
        if carrier.is_none() && value.as_str() == Some(digest) {
            carrier = Some(value);
        }
    }
    if let Some(value) = carrier {
        *value = full;
    }
    Ok(())
}

fn attribution_digest(attribution: &PublicAttribution) -> CoreResult<String> {
    Ok(crate::ids::sha256_hex(&serde_json::to_vec(attribution).map_err(crate::CoreError::internal)?))
}

fn valid_notice_origin(origin: &CommunityFork) -> bool {
    !origin.public_deck_id.trim().is_empty() && origin.public_version > 0
}

fn credit_references(cards: &[Card]) -> BTreeMap<&str, Vec<CommunityFork>> {
    let mut references = BTreeMap::<_, Vec<_>>::new();
    for card in cards {
        let Some(digest) = card.attributes.get("community_attribution").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(origin) = card
            .attributes
            .get("community_origin")
            .and_then(|value| serde_json::from_value::<CommunityFork>(value.clone()).ok())
            .filter(valid_notice_origin)
        else {
            continue;
        };
        let origins = references.entry(digest).or_default();
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    references
}

fn collect_referenced_notices(
    primary: Option<&CommunityDeckNotice>,
    candidates: impl IntoIterator<Item = CommunityDeckNotice>,
    mut references: BTreeMap<&str, Vec<CommunityFork>>,
    notices: &mut CommunityNotices,
) -> CoreResult<()> {
    if let Some(primary) = primary
        && let Some(origins) = references.get_mut(attribution_digest(&primary.attribution)?.as_str())
    {
        origins.retain(|origin| origin != &primary.origin);
    }
    for (digest, origins) in &mut references {
        if let Some(notice) = notices.get(*digest) {
            origins.retain(|origin| !notice.origins.contains(origin));
        }
    }
    references.retain(|_, origins| !origins.is_empty());
    for candidate in candidates {
        if references.is_empty() {
            break;
        }
        let digest = attribution_digest(&candidate.attribution)?;
        if let Some(origins) = references.get_mut(digest.as_str())
            && let Some(index) = origins.iter().position(|origin| origin == &candidate.origin)
        {
            origins.swap_remove(index);
            notices
                .entry(digest)
                .or_insert_with(|| CommunityAttributionNotice { origins: vec![], attribution: candidate.attribution })
                .origins
                .push(candidate.origin);
        }
    }
    for notice in notices.values_mut() {
        notice
            .origins
            .sort_by(|a, b| (&a.public_deck_id, a.public_version).cmp(&(&b.public_deck_id, b.public_version)));
        notice.origins.dedup();
    }
    Ok(())
}

/// 只挑选与卡片来源和摘要相符的通知，未解析的旧卡引用保留原样。
pub fn referenced_deck_notices(
    primary: Option<&CommunityDeckNotice>,
    candidates: impl IntoIterator<Item = CommunityDeckNotice>,
    mut notices: CommunityNotices,
    cards: &[Card],
) -> CoreResult<CommunityNotices> {
    let references = credit_references(cards);
    notices.retain(|digest, notice| {
        let Some(origins) = references.get(digest.as_str()) else { return false };
        notice.origins.retain(|origin| origins.contains(origin));
        !notice.origins.is_empty() && attribution_digest(&notice.attribution).is_ok_and(|hash| &hash == digest)
    });
    collect_referenced_notices(primary, candidates, references, &mut notices)?;
    Ok(notices)
}

pub fn export_deck_notices(
    primary: Option<&CommunityDeckNotice>,
    candidates: Vec<CommunityDeckNotice>,
    notices: CommunityNotices,
    cards: &mut [Card],
) -> CoreResult<CommunityNotices> {
    let notices = referenced_deck_notices(primary, candidates, notices, cards)?;
    // 旧客户端忽略摘要索引，仍可从旧版卡片属性读取完整署名。
    for (digest, notice) in &notices {
        for origin in &notice.origins {
            export_credit_carrier(origin, &notice.attribution, digest, cards)?;
        }
    }
    export_deck_notice(primary, cards)?;
    Ok(notices)
}

pub fn import_deck_notices(
    primary: Option<&CommunityDeckNotice>,
    notices: &mut CommunityNotices,
    cards: &[Card],
) -> CoreResult<()> {
    if let Some(primary) = primary {
        if !valid_notice_origin(&primary.origin) {
            return Err(crate::CoreError::invalid("invalid community notice origin"));
        }
        crate::imports::json_bytes(&primary.attribution, 128 * 1024)?;
    }
    for (digest, notice) in notices.iter() {
        if notice.origins.is_empty() || !notice.origins.iter().all(valid_notice_origin) {
            return Err(crate::CoreError::invalid("invalid community notice origin"));
        }
        crate::imports::json_bytes(&notice.attribution, 128 * 1024)?;
        if &attribution_digest(&notice.attribution)? != digest {
            return Err(crate::CoreError::invalid("community notice digest mismatch"));
        }
    }
    // 旧包可以用一张卡携带正文，只有与实际摘要和来源匹配的正文才补入卡组。
    let inline = cards.iter().filter_map(inline_deck_notice);
    collect_referenced_notices(primary, inline, credit_references(cards), notices)
}

fn inline_deck_notice(card: &Card) -> Option<CommunityDeckNotice> {
    let attribution = card.attributes.get("community_attribution")?;
    if !attribution.is_object() {
        return None;
    }
    Some(CommunityDeckNotice {
        origin: serde_json::from_value(card.attributes.get("community_origin")?.clone()).ok()?,
        attribution: serde_json::from_value(attribution.clone()).ok()?,
    })
}

pub fn hydrate_deck_credit(notices: &CommunityNotices, card: &mut Card) -> CoreResult<()> {
    if let Some(digest) = card.attributes.get("community_attribution").and_then(serde_json::Value::as_str)
        && let Some(notice) = notices.get(digest)
        && let Some(origin) = card
            .attributes
            .get("community_origin")
            .and_then(|value| serde_json::from_value::<CommunityFork>(value.clone()).ok())
        && notice.origins.contains(&origin)
        && attribution_digest(&notice.attribution)? == digest
    {
        card.attributes.insert(
            "community_attribution".into(),
            serde_json::to_value(&notice.attribution).map_err(crate::CoreError::internal)?,
        );
    }
    Ok(())
}

/// 客户端编辑时可能原样回传响应展开的署名，仍保留该卡的已存储摘要。
pub(crate) fn round_trip_fork_credit_digest<'a>(card: &'a Card, draft: &CardDraft) -> Option<&'a serde_json::Value> {
    let origin = card.attributes.get("community_origin")?;
    let stored = card.attributes.get("community_attribution")?;
    let digest = stored.as_str()?;
    let returned = draft.attributes.get("community_attribution")?;
    if card.deck_id != draft.deck_id
        || draft.attributes.get("community_origin") != Some(origin)
        || !returned.is_object()
    {
        return None;
    }
    let attribution: PublicAttribution = serde_json::from_value(returned.clone()).ok()?;
    let bytes = serde_json::to_vec(&attribution).ok()?;
    (crate::ids::sha256_hex(&bytes) == digest && serde_json::to_value(attribution).ok()?.eq(returned)).then_some(stored)
}

/// 从署名正文识别仓储使用的 UUID 表示，包括嵌在路径里的标识。
pub fn attribution_uuids(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('-').filter_map(|(dash, _)| {
        let candidate = text.get(dash.checked_sub(8)?..dash + 28)?;
        uuid::Uuid::try_parse_ascii(candidate.as_bytes()).ok().map(|_| candidate)
    })
}

/// 登录身份由调用方从会话取得，不能从目录查询参数指定。
#[derive(Clone, Copy)]
pub enum CatalogViewer<'a> {
    Anonymous,
    Account { user_id: &'a str },
}

/// 所有读取仅限公开投影和治理记录，每次翻页、重放和按版本点读均重新判断可见性。
/// 已撤展、下架、墓碑或被封禁的作者一律不可读；登录者另查自己的隐藏和屏蔽。
/// 查询不关联租户、作者私有绑定或学习表。分享页按访客或当前会话读取当前版本。
#[async_trait]
pub trait PublicCatalogRepo: Send + Sync {
    async fn list(&self, account: &AccountPrincipal, query: &PublicCatalogQuery) -> CoreResult<PublicCatalogPage>;
    async fn search(&self, viewer: CatalogViewer<'_>, query: &PublicCatalogQuery) -> CoreResult<PublicCatalogPage>;
    async fn detail(
        &self,
        viewer: CatalogViewer<'_>,
        public_deck_id: &str,
        version: Option<u32>,
    ) -> CoreResult<Option<PublicDeckDetail>>;
    /// `preferred_language` 为主要语言标签时，先返回该语言的卡组，再返回其余卡组。
    async fn previews(
        &self,
        viewer: CatalogViewer<'_>,
        cursor: Option<&str>,
        limit: u32,
        preferred_language: Option<&str>,
    ) -> CoreResult<AnonymousCommunityFeed>;
}

/// 服务器构造并保存的 RFC 8785 摘要输入；绝不放入公开投影。
#[derive(Serialize, Deserialize)]
pub struct CanonicalCommunityProposal {
    pub tenant_id: String,
    pub user_id: String,
    pub client_id: Option<String>,
    pub grant_id: Option<String>,
    pub target: PublicationTarget,
    pub source_deck_id: String,
    pub source_deck_revision: u32,
    pub cards: Vec<CommunitySourceCard>,
    pub snapshot: PublicDeckSnapshot,
}

#[derive(Serialize)]
pub struct CommunityPublicationStatus {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<CommunityFork>,
}

/// 每账户滚动十五分钟内的默认 MCP 提案上限。
pub const DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES: u32 = 10;

#[async_trait]
pub trait CommunityPublicationRepo: Send + Sync {
    /// 只读取该工作区卡组保存的署名，供普通内容包导出。
    async fn deck_notices(
        &self,
        tenant_id: &str,
        deck_id: &str,
    ) -> CoreResult<(Option<CommunityDeckNotice>, Vec<CommunityDeckNotice>, CommunityNotices)>;
    async fn propose(
        &self,
        tenant_id: &str,
        actor: &Principal,
        request: &CommunityProposalRequest,
        public_base_url: Option<&str>,
        agent_proposal_limit: u32,
    ) -> CoreResult<CommunityProposalPreview>;
    async fn publication_status(
        &self,
        tenant_id: &str,
        actor: &Principal,
        proposal_id: &str,
    ) -> CoreResult<CommunityPublicationStatus>;
    async fn proposal(
        &self,
        account: &AccountPrincipal,
        proposal_id: &str,
    ) -> CoreResult<Option<CommunityProposalPreview>>;
    async fn pending(&self, tenant_id: &str, actor: &Principal) -> CoreResult<Vec<CommunityProposalPreview>>;

    /// 本人在此工作区公开、目前仍可见的卡组，最近发布的在前。
    async fn published(&self, tenant_id: &str, actor: &Principal) -> CoreResult<Vec<PublishedDeck>>;
    /// 第一方本人确认，重查绑定、修订、许可与可见性，CAS 和消费提案同事务提交。
    async fn approve(
        &self,
        tenant_id: &str,
        actor: &Principal,
        approval: &CommunityApproval,
        public_base_url: Option<&str>,
    ) -> CoreResult<PublicDeckDetail> {
        self.approve_with_recordings(tenant_id, actor, approval, public_base_url, false).await
    }
    async fn approve_with_recordings(
        &self,
        tenant_id: &str,
        actor: &Principal,
        approval: &CommunityApproval,
        public_base_url: Option<&str>,
        recordings_ready: bool,
    ) -> CoreResult<PublicDeckDetail>;
    async fn approval_recording_sources(
        &self,
        tenant_id: &str,
        actor: &Principal,
        approval: &CommunityApproval,
    ) -> CoreResult<Vec<(String, AssetRef)>>;
    async fn catalog_recording(
        &self,
        viewer: CatalogViewer<'_>,
        id: &str,
        version: u32,
        clip: &str,
    ) -> CoreResult<Option<AssetRef>>;
    async fn reject(&self, tenant_id: &str, actor: &Principal, proposal_id: &str) -> CoreResult<()>;
    async fn unpublish(&self, tenant_id: &str, actor: &Principal, command: &CommunityUnpublish) -> CoreResult<()>;
    /// 与目标成员写权限、源版可见性和去重人数在同一事务中处理。
    async fn fork(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityFork,
        card_write_limit: Option<i64>,
        public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkReceipt> {
        self.fork_with_recordings(tenant_id, actor, command, card_write_limit, public_base_url, false).await
    }
    async fn fork_with_recordings(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityFork,
        card_write_limit: Option<i64>,
        public_base_url: Option<&str>,
        recordings_ready: bool,
    ) -> CoreResult<CommunityForkReceipt>;
    async fn fork_recording_source(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityFork,
    ) -> CoreResult<PublicDeckDetail>;
    async fn fork_update_recording_source(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityForkUpdate,
    ) -> CoreResult<Option<PublicDeckDetail>>;
    async fn current_fork(
        &self,
        tenant_id: &str,
        actor: &Principal,
        public_deck_id: &str,
        deck_id: Option<&str>,
    ) -> CoreResult<Option<CommunityForkReceipt>>;
    async fn fork_diff(
        &self,
        tenant_id: &str,
        actor: &Principal,
        query: &CommunityForkDiffQuery,
        public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkDiff>;
    async fn fork_overlap(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityFork,
    ) -> CoreResult<CommunityForkOverlap>;
    async fn update_fork(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityForkUpdate,
        card_write_limit: Option<i64>,
        public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkUpdateReceipt> {
        self.update_fork_with_recordings(tenant_id, actor, command, card_write_limit, public_base_url, false).await
    }
    async fn update_fork_with_recordings(
        &self,
        tenant_id: &str,
        actor: &Principal,
        command: &CommunityForkUpdate,
        card_write_limit: Option<i64>,
        public_base_url: Option<&str>,
        recordings_ready: bool,
    ) -> CoreResult<CommunityForkUpdateReceipt>;
    /// 为已获授权的响应卡片解析逐版署名，存储的卡片修订保持原样。
    async fn hydrate_historical_fork_credits(&self, tenant_id: &str, cards: &mut [Card]) -> CoreResult<()>;
}

#[async_trait]
pub trait CommunityAccountRepo: Send + Sync {
    async fn preferences(&self, account: &AccountPrincipal) -> CoreResult<AccountFeedPreferences>;
    async fn set_preferences(
        &self,
        account: &AccountPrincipal,
        update: &AccountFeedPreferenceUpdate,
    ) -> CoreResult<AccountFeedPreferences>;
    async fn author_profile(&self, tenant_id: &str, actor: &Principal) -> CoreResult<CommunityAuthorProfile>;
    async fn set_author_profile(
        &self,
        tenant_id: &str,
        actor: &Principal,
        update: &CommunityAuthorProfileUpdate,
    ) -> CoreResult<CommunityAuthorProfile>;
    async fn subscriptions(
        &self,
        account: &AccountPrincipal,
        query: &CommunityListQuery,
    ) -> CoreResult<CommunitySubscriptionsPage>;
    async fn hidden_decks(
        &self,
        account: &AccountPrincipal,
        query: &CommunityListQuery,
    ) -> CoreResult<CommunityHiddenDecksPage>;
    async fn blocked_authors(
        &self,
        account: &AccountPrincipal,
        query: &CommunityListQuery,
    ) -> CoreResult<CommunityBlockedAuthorsPage>;
    async fn subscribe(&self, account: &AccountPrincipal, command: &CommunitySubscription) -> CoreResult<()>;
    async fn hide(&self, account: &AccountPrincipal, command: &CommunityHide) -> CoreResult<()>;
    async fn block(&self, account: &AccountPrincipal, command: &CommunityBlock) -> CoreResult<()>;
    async fn report(&self, account: &AccountPrincipal, command: &CommunityReport) -> CoreResult<()>;
    async fn owner_card_reports(
        &self,
        tenant_id: &str,
        actor: &Principal,
        query: &CommunityListQuery,
    ) -> CoreResult<CommunityCardReportsPage>;
}

#[async_trait]
pub trait CommunityInstanceRepo: Send + Sync {
    async fn admit_community_account(&self, account: &AccountPrincipal) -> CoreResult<()>;
    async fn seed_community(&self) -> CoreResult<()>;
}

pub enum ModerationAction {
    TakeDown { public_deck_id: String, expected_version: u32 },
    Restore { public_deck_id: String, expected_version: u32 },
    Unpublish { public_deck_id: String, expected_version: u32 },
    BanPublication { user_id: String },
    BanAccount { user_id: String },
    LiftBan { user_id: String },
}

#[derive(Serialize)]
pub struct ModerationReport {
    pub category: String,
    pub publisher_user_id: Option<String>,
    pub report_id: String,
    pub reporter_user_id: String,
    pub report: CommunityReport,
    pub created_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_snapshot: Option<PublicCardSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_in_version: Option<u32>,
}

/// 维护入口在验证第一方会话后以部署配置核对账户。
pub struct CommunityOperator(AccountPrincipal);

impl CommunityOperator {
    pub fn from_pinned_session(account: AccountPrincipal, pinned_ids: &[String]) -> CoreResult<Self> {
        if account.session_id.is_none()
            || account.session_access_hash.is_none()
            || account.legacy_issued_at.is_some()
            || !pinned_ids.contains(&account.user_id)
        {
            return Err(crate::CoreError::Forbidden("pinned operator session required".into()));
        }
        Ok(Self(account))
    }

    pub fn account(&self) -> &AccountPrincipal {
        &self.0
    }
}

/// 调用方已验证回环入口和固定维护者配置；操作再次确认第一方会话，并在同一事务写入审计。
#[async_trait]
pub trait CommunityModerationRepo: Send + Sync {
    async fn reports(
        &self,
        operator: &CommunityOperator,
        after_id: Option<&str>,
        limit: u32,
    ) -> CoreResult<Vec<ModerationReport>>;
    async fn moderate(&self, operator: &CommunityOperator, action: &ModerationAction, reason: &str) -> CoreResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn proposal_fixture_digest_binds_private_context_revisions_and_snapshot() {
        let fixtures: BTreeMap<_, _> = examples::all_fixtures().into_iter().collect();
        let request: CommunityProposalRequest =
            serde_json::from_value(fixtures["community-proposal-request"].clone()).unwrap();
        let canonical = CanonicalCommunityProposal {
            tenant_id: "workspace".into(),
            user_id: "account".into(),
            client_id: Some("client".into()),
            grant_id: Some("grant".into()),
            target: request.target,
            source_deck_id: request.source_deck_id,
            source_deck_revision: request.source_deck_revision,
            cards: request.cards,
            snapshot: serde_json::from_value(fixtures["public-deck-snapshot"].clone()).unwrap(),
        };
        // 本测试向量仅含 ASCII 键和小整数；生产写端须按 RFC 8785 编码完整输入。
        let mut value = serde_json::to_value(canonical).unwrap();
        value.sort_all_objects();
        let bytes = serde_json::to_vec(&value).unwrap();
        let digest = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes));
        assert_eq!(fixtures["community-approval"]["snapshot_digest"], digest);
        assert_eq!(fixtures["community-proposal-receipt"]["snapshot_digest"], digest);
        for path in ["/snapshot/cards/0/front/0/title_lang", "/snapshot/cards/0/back/1/lang"] {
            let mut updated = value.clone();
            *updated.pointer_mut(path).unwrap() = serde_json::json!("en-GB");
            updated.sort_all_objects();
            assert_ne!(crate::ids::sha256_hex(&serde_json::to_vec(&updated).unwrap()), digest);
        }
        value["cards"][0]["public_tags"] = serde_json::json!(["cmd:find"]);
        value.sort_all_objects();
        assert_ne!(crate::ids::sha256_hex(&serde_json::to_vec(&value).unwrap()), digest);
    }

    #[test]
    fn portable_attribution_reference_matches_the_mobile_credit_fixture() {
        let (_, fixture) =
            examples::all_fixtures().into_iter().find(|(name, _)| *name == "deck-pack-community").unwrap();
        let pack: DeckPack = serde_json::from_value(fixture).unwrap();
        let attribution = pack.community_notice.unwrap().attribution;
        let bytes = serde_json::to_vec(&attribution).unwrap();
        assert_eq!(crate::ids::sha256_hex(&bytes), "f70a2030c0d73abfbf68a14eee79234dc213e6d4eed5d187d1cf3ddcbe717bfa");
    }

    #[test]
    fn identical_credits_use_one_digest_for_multiple_versions() {
        let (_, fixture) =
            examples::all_fixtures().into_iter().find(|(name, _)| *name == "deck-pack-community").unwrap();
        let pack: DeckPack = serde_json::from_value(fixture).unwrap();
        let v2 = pack.community_notice.unwrap();
        let v1 = CommunityDeckNotice {
            origin: CommunityFork { public_version: 1, ..v2.origin.clone() },
            attribution: v2.attribution.clone(),
        };
        let mut cards = vec![pack.cards[0].clone(); 2];
        cards[1].attributes.insert("community_origin".into(), serde_json::to_value(&v2.origin).unwrap());
        let digest = attribution_digest(&v1.attribution).unwrap();
        let notices =
            export_deck_notices(None, vec![v2.clone(), v1.clone()], CommunityNotices::new(), &mut cards).unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[&digest].origins, [v1.origin, v2.origin]);
        assert_eq!(notices[&digest].attribution, v1.attribution);
    }
}
