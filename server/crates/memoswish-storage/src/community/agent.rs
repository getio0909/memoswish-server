use super::*;
use memoswish_core::oauth::OAuthGrant;
use sqlx::Database;

impl Repo {
    // 调用者已在同一事务核验并锁定原始访问令牌。绑定从数据库取出，工具参数不能指定。
    pub(super) async fn proposal_binding(tx: &mut Tx<'_>, tenant: &str, p: &Principal) -> CoreResult<(String, String)> {
        let hash = p.session_access_hash.as_deref().and_then(|v| v.strip_prefix("oauth:")).ok_or_else(missing)?;
        sqlx::query_as(
            "SELECT g.client_id,g.id FROM oauth_tokens t JOIN oauth_grants g ON t.grant_id=g.id AND t.tenant_id=g.tenant_id
             WHERE t.tenant_id=$1 AND t.hash=$2 AND g.user_id=$3",
        ).bind(tenant).bind(hash).bind(&p.user_id).fetch_optional(&mut **tx).await.map_err(db)?.ok_or_else(missing)
    }

    pub(super) async fn proposal_author(
        tx: &mut Tx<'_>,
        tenant: &str,
        p: &Principal,
        name: &str,
    ) -> CoreResult<PublicAuthor> {
        let id = sqlx::query_scalar(
            "SELECT public_author_id FROM community_author_bindings
              WHERE tenant_id=$1 AND user_id=$2 AND pseudonym=$3",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or_else(|| CoreError::invalid(PROPOSAL_PSEUDONYM_MESSAGE))?;
        Ok(PublicAuthor { public_author_id: id, pseudonym: name.into() })
    }

    pub(super) async fn check_proposal_budget(tx: &mut Tx<'_>, user: &str, limit: u32) -> CoreResult<()> {
        // 同一生命周期锁串行化不同工作区的提案；批准或拒绝均不提前归还十五分钟窗口内的名额。
        let now = Self::asset_now(tx).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM community_proposal_usage WHERE user_id=$1 AND expires_at_ms>$2",
        )
        .bind(user)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        if count >= i64::from(limit) {
            return Err(CoreError::QuotaExceeded("community proposal rate limit reached".into()));
        }
        Ok(())
    }

    pub(super) async fn check_proposal_grant(
        tx: &mut Tx<'_>,
        tenant: &str,
        p: &Principal,
        client: &str,
        id: &str,
    ) -> CoreResult<()> {
        // 批准不依赖已轮换的访问令牌。锁住授权与客户端，阻止撤权和批准同时提交。
        let query = "SELECT CAST(g.metadata AS TEXT),g.expires_at,c.expires_at FROM oauth_grants g
            JOIN oauth_clients c ON c.id=g.client_id
            WHERE g.tenant_id=$1 AND g.user_id=$2 AND g.client_id=$3 AND g.id=$4 AND g.revoked=0";
        let sql = if Db::NAME == "PostgreSQL" { format!("{query} FOR SHARE") } else { query.into() };
        let denied = || CoreError::Forbidden("originating community grant is no longer valid".into());
        let (body, grant_expiry, client_expiry): (String, i64, i64) = sqlx::query_as(&sql)
            .bind(tenant)
            .bind(&p.user_id)
            .bind(client)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .ok_or_else(denied)?;
        let grant: OAuthGrant = parse(&body)?;
        let now = Self::asset_now(tx).await? / 1000;
        if grant.id != id
            || grant.client_id != client
            || grant.user_id != p.user_id
            || grant.tenant_id != tenant
            || grant.generations != p.credential_generations()?
            || grant_expiry <= now
            || client_expiry <= now
            || !grant.scopes.iter().any(|s| s == Permission::CommunityPublish.as_scope())
        {
            return Err(denied());
        }
        Ok(())
    }
}
