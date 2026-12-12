//! 社区第一方身份、账户准入与公开查询入口。
use crate::Services;
use memoswish_core::{AccountPrincipal, CoreResult, community::CatalogViewer, repo::Repository};
use memoswish_protocol::*;
use std::sync::Arc;

impl Services {
    pub fn community(&self) -> Arc<dyn Repository> {
        self.content.import_repository()
    }
    pub async fn community_account(&self, bearer: &str) -> CoreResult<AccountPrincipal> {
        let repo = self.community();
        account_session(repo.as_ref(), bearer).await
    }
    pub async fn submit_community_report(
        &self,
        account: &AccountPrincipal,
        command: &CommunityReport,
    ) -> CoreResult<()> {
        self.limiter.check(&format!("community-report:{}", account.user_id), 1.0).await?;
        self.community().report(account, command).await
    }
    pub async fn anonymous_community(
        &self,
        cursor: Option<&str>,
        limit: u32,
        preferred_language: Option<&str>,
    ) -> CoreResult<AnonymousCommunityFeed> {
        self.community().previews(CatalogViewer::Anonymous, cursor, limit, preferred_language).await
    }
}

pub(crate) async fn account_session(repo: &dyn Repository, bearer: &str) -> CoreResult<AccountPrincipal> {
    let hash = memoswish_auth::sessions::access_hash(bearer)?;
    let s = repo.session_access(&hash).await?;
    let account = AccountPrincipal {
        session_id: Some(s.family.id),
        session_access_hash: Some(hash),
        user_id: s.family.user_id,
        generation: s.family.generation,
        legacy_issued_at: None,
    };
    repo.admit_community_account(&account).await?;
    Ok(account)
}
