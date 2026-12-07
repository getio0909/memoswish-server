//! 运营身份仅由第一方访问凭据与部署固定的账户共同确定。
use memoswish_core::{CoreResult, community::CommunityOperator, repo::Repository};

pub async fn operator(repo: &dyn Repository, token: &str, pinned_ids: &[String]) -> CoreResult<CommunityOperator> {
    let account = crate::community::account_session(repo, token).await?;
    CommunityOperator::from_pinned_session(account, pinned_ids)
}
