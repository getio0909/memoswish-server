//! 生命周期仓储显式绑定租户和原始主体。
use crate::{CoreResult, Principal, content::CardMutation};
use async_trait::async_trait;
use memoswish_protocol::*;
#[async_trait]
pub trait ContentLifecycleRepo: Send + Sync {
    async fn insert_authored_deck(&self, tenant_id: &str, principal: &Principal, deck: &Deck) -> CoreResult<()>;
    async fn author_cards(
        &self,
        tenant_id: &str,
        principal: &Principal,
        mutations: &[CardMutation],
    ) -> CoreResult<Vec<Card>>;
    /// 在同一事务里跳过组内已有的卡片，写入其余的；返回写入张数和更新后的卡组。
    async fn add_deck_cards(
        &self,
        tenant_id: &str,
        principal: &Principal,
        deck_id: &str,
        saves: Vec<CardSave>,
    ) -> CoreResult<(u32, Deck)>;
    async fn author_card(
        &self,
        tenant_id: &str,
        principal: &Principal,
        mutation: &CardMutation,
        report_id: Option<&str>,
    ) -> CoreResult<Card>;
    async fn edit_deck(
        &self,
        tenant_id: &str,
        principal: &Principal,
        deck_id: &str,
        edit: &DeckEdit,
    ) -> CoreResult<Deck>;
    async fn content_revisions(
        &self,
        tenant_id: &str,
        principal: &Principal,
        card_id: &str,
        before: u64,
        limit: u32,
    ) -> CoreResult<Vec<CardRevision>>;
    async fn create_content_report(
        &self,
        tenant_id: &str,
        principal: &Principal,
        card_id: &str,
        report: &ReportCreate,
    ) -> CoreResult<ContentReport>;
    async fn content_reports(
        &self,
        tenant_id: &str,
        principal: &Principal,
        card_id: &str,
        offset: u32,
        limit: u32,
    ) -> CoreResult<Vec<ContentReport>>;
    /// `query` 只比对卡片上看得见的文字，不区分大小写。
    async fn visible_cards(
        &self,
        tenant_id: &str,
        deck_id: Option<&str>,
        drafts: bool,
        query: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> CoreResult<Vec<Card>>;
}
