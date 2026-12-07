//! 社区公开读取与私有写入边界；具体事务和路由由后续切片实现。
use async_trait::async_trait;
use memoswish_protocol::*;
use serde::{Deserialize, Serialize};

use crate::{AccountPrincipal, CoreResult, Principal};

/// 可向发布者返回的固定错误，不含被拒绝的私有值。
pub const PRIVATE_ATTRIBUTION_MESSAGE: &str = "required public attribution contains private information";

pub const PROPOSAL_PSEUDONYM_MESSAGE: &str =
    "Ask the publisher to save a public pseudonym in the app and use that exact pseudonym in the proposal.";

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
    let origin = serde_json::to_value(&notice.origin).map_err(crate::CoreError::internal)?;
    let full = serde_json::to_value(&notice.attribution).map_err(crate::CoreError::internal)?;
    let references = cards
        .iter_mut()
        .filter(|c| c.attributes.get("community_origin") == Some(&origin))
        .filter_map(|c| c.attributes.get_mut("community_attribution"));
    let digest = crate::ids::sha256_hex(&serde_json::to_vec(&notice.attribution).map_err(crate::CoreError::internal)?);
    let mut carrier = None;
    for value in references {
        if value == &full {
            return Ok(());
        }
        if carrier.is_none() && value.as_str() == Some(&digest) {
            carrier = Some(value);
        }
    }
    if let Some(value) = carrier {
        *value = full;
    }
    Ok(())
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
    async fn detail(
        &self,
        viewer: CatalogViewer<'_>,
        public_deck_id: &str,
        version: Option<u32>,
    ) -> CoreResult<Option<PublicDeckDetail>>;
    async fn previews(
        &self,
        viewer: CatalogViewer<'_>,
        cursor: Option<&str>,
        limit: u32,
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
    async fn deck_notice(&self, tenant_id: &str, deck_id: &str) -> CoreResult<Option<CommunityDeckNotice>>;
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
    /// 第一方本人确认，重查绑定、修订、许可与可见性，CAS 和消费提案同事务提交。
    async fn approve(
        &self,
        tenant_id: &str,
        actor: &Principal,
        approval: &CommunityApproval,
        public_base_url: Option<&str>,
    ) -> CoreResult<PublicDeckDetail>;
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
    ) -> CoreResult<CommunityForkReceipt>;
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
}
