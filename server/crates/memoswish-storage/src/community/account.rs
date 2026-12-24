// 账户关系由本人会话确定，集合游标不暴露成员或租户身份。
use super::catalog::{Position, limit, scope, summary};
use super::*;

impl Repo {
    pub(super) async fn community_account(&self, a: &AccountPrincipal) -> CoreResult<Tx<'_>> {
        let mut tx = self.lifecycle_tx(&[]).await?;
        if a.session_id.is_none() {
            return Err(CoreError::Unauthorized("first-party account session required".into()));
        }
        let hash = a.session_access_hash.as_deref().ok_or_else(|| CoreError::Unauthorized("missing session".into()))?;
        let access = Self::session_access_tx(&mut tx, hash).await?;
        if Some(&access.family.id) != a.session_id.as_ref()
            || access.family.user_id != a.user_id
            || access.family.generation != a.generation
        {
            return Err(CoreError::Unauthorized("account session changed".into()));
        }
        Self::privacy_collection_tx(&mut tx, access.credential.tenant_id.as_deref().unwrap_or(""), &a.user_id).await?;
        Self::check_account_ban(&mut tx, &a.user_id).await?;
        Ok(tx)
    }
    pub(super) async fn remember_author(
        tx: &mut Tx<'_>,
        tenant: &str,
        p: &Principal,
        name: &str,
    ) -> CoreResult<PublicAuthor> {
        let name = name.trim();
        if crate::community::privacy::private_text_pattern(name, None) {
            return Err(CoreError::invalid(PRIVATE_ATTRIBUTION_MESSAGE));
        }
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(CoreError::invalid("invalid community pseudonym"));
        }
        let id: Option<String> = sqlx::query_scalar(
            "SELECT public_author_id FROM community_author_bindings WHERE tenant_id=$1 AND user_id=$2",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
        let id = match id {
            Some(id) => id,
            None => {
                let id = new_id();
                sqlx::query("INSERT INTO community_authors(public_author_id) VALUES($1)")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await
                    .map_err(db)?;
                id
            }
        };
        sqlx::query(
            "INSERT INTO community_author_bindings(tenant_id,user_id,public_author_id,pseudonym)
             VALUES($1,$2,$3,$4)
             ON CONFLICT(tenant_id,user_id) DO UPDATE
             SET pseudonym=excluded.pseudonym",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(&id)
        .bind(name)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(PublicAuthor { public_author_id: id, pseudonym: name.into() })
    }

    pub(super) async fn advance_subscription(tx: &mut Tx<'_>, user: &str, q: &CommunityFork) -> CoreResult<()> {
        sqlx::query(
            "UPDATE community_subscriptions
             SET baseline_version=$3
             WHERE user_id=$1
             AND public_deck_id=$2
             AND baseline_version<$3",
        )
        .bind(user)
        .bind(&q.public_deck_id)
        .bind(i64::from(q.public_version))
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(())
    }
    pub(crate) async fn community_erase(tx: &mut Tx<'_>, tenant: Option<&str>, user: Option<&str>) -> CoreResult<()> {
        let (column, id) = match (tenant, user) {
            (Some(t), None) => ("tenant_id", t),
            (None, Some(u)) => ("user_id", u),
            _ => return Err(CoreError::internal("invalid community erasure scope")),
        };
        let authors = format!("SELECT public_author_id FROM community_author_bindings WHERE {column}=$1");
        for sql in [
            format!("UPDATE community_catalog SET visibility='tombstone' WHERE public_author_id IN ({authors})"),
            format!(
                "DELETE
             FROM community_source_decks
             WHERE public_deck_id IN (SELECT public_deck_id
             FROM community_catalog
             WHERE public_author_id IN ({authors}))"
            ),
            format!("DELETE FROM community_author_bindings WHERE {column}=$1"),
            format!("DELETE FROM community_proposals WHERE {column}=$1"),
        ] {
            sqlx::query(&sql).bind(id).execute(&mut **tx).await.map_err(db)?;
        }
        if user.is_some() {
            // 共享卡组和署名仍在工作区，仅清除已擦除账户的私有归属。
            let without_owner = if <Db as sqlx::Database>::NAME == "PostgreSQL" {
                "CAST(CAST(d.community_notice AS JSONB) - 'owner_user_id' AS TEXT)"
            } else {
                "json_remove(d.community_notice, '$.owner_user_id')"
            };
            let owner = super::publication::deck_owner_sql();
            sqlx::query(&format!("UPDATE decks AS d SET community_notice={without_owner} WHERE {owner}=$1"))
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            sqlx::query(
                "UPDATE community_catalog
             SET added_by_count=added_by_count-1
             WHERE public_deck_id IN (SELECT public_deck_id
             FROM community_additions
             WHERE user_id=$1)",
            )
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db)?;
            for table in [
                "community_additions",
                "community_subscriptions",
                "account_feed_preferences",
                "community_hidden_decks",
                "community_blocked_authors",
                "community_reports",
                "community_bans",
            ] {
                sqlx::query(&format!("DELETE FROM {table} WHERE user_id=$1"))
                    .bind(id)
                    .execute(&mut **tx)
                    .await
                    .map_err(db)?;
            }
        } else {
            sqlx::query("DELETE FROM community_forks WHERE tenant_id=$1")
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(db)?;
        }
        Ok(())
    }
}

#[async_trait]
impl CommunityAccountRepo for Repo {
    async fn preferences(&self, a: &AccountPrincipal) -> CoreResult<AccountFeedPreferences> {
        let mut tx = self.community_account(a).await?;
        let value: Option<i32> =
            sqlx::query_scalar("SELECT only_own_knowledge FROM account_feed_preferences WHERE user_id=$1")
                .bind(&a.user_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        Ok(AccountFeedPreferences { only_own_knowledge: value == Some(1) })
    }
    async fn set_preferences(
        &self,
        a: &AccountPrincipal,
        q: &AccountFeedPreferenceUpdate,
    ) -> CoreResult<AccountFeedPreferences> {
        let mut tx = self.community_account(a).await?;
        sqlx::query(
            "INSERT INTO account_feed_preferences(user_id,only_own_knowledge)
             VALUES($1,$2)
             ON CONFLICT(user_id) DO UPDATE
             SET only_own_knowledge=excluded.only_own_knowledge",
        )
        .bind(&a.user_id)
        .bind(i32::from(q.only_own_knowledge))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(AccountFeedPreferences { only_own_knowledge: q.only_own_knowledge })
    }
    async fn author_profile(&self, tenant: &str, p: &Principal) -> CoreResult<CommunityAuthorProfile> {
        let mut tx = self.community_workspace(tenant, p, super::publication::Access::Profile).await?;
        let author = sqlx::query(
            "SELECT public_author_id,pseudonym
             FROM community_author_bindings
             WHERE tenant_id=$1
             AND user_id=$2",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .map(|r| PublicAuthor { public_author_id: r.get(0), pseudonym: r.get(1) });
        Ok(CommunityAuthorProfile { author })
    }
    async fn set_author_profile(
        &self,
        tenant: &str,
        p: &Principal,
        q: &CommunityAuthorProfileUpdate,
    ) -> CoreResult<CommunityAuthorProfile> {
        let mut tx = self.community_workspace(tenant, p, super::publication::Access::Profile).await?;
        let author = Self::remember_author(&mut tx, tenant, p, &q.pseudonym).await?;
        tx.commit().await.map_err(db)?;
        Ok(CommunityAuthorProfile { author: Some(author) })
    }
    async fn subscribe(&self, a: &AccountPrincipal, q: &CommunitySubscription) -> CoreResult<()> {
        let mut tx = self.community_account(a).await?;
        if q.subscribed {
            let d =
                Self::visible_detail(&mut tx, CatalogViewer::Account { user_id: &a.user_id }, &q.public_deck_id, None)
                    .await?
                    .ok_or_else(missing)?;
            sqlx::query(
                "INSERT INTO community_subscriptions(user_id,public_deck_id,baseline_version)
             VALUES($1,$2,$3)
             ON CONFLICT DO NOTHING",
            )
            .bind(&a.user_id)
            .bind(&q.public_deck_id)
            .bind(i64::from(d.public_version))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        } else {
            sqlx::query("DELETE FROM community_subscriptions WHERE user_id=$1 AND public_deck_id=$2")
                .bind(&a.user_id)
                .bind(&q.public_deck_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }
    async fn subscriptions(
        &self,
        a: &AccountPrincipal,
        q: &CommunityListQuery,
    ) -> CoreResult<CommunitySubscriptionsPage> {
        let n = limit(q.limit)?;
        let binding = scope("subscriptions", &a.user_id)?;
        let pos = Position::decode(q.cursor.as_deref(), &binding)?;
        let mut tx = self.community_account(a).await?;
        let sql = format!(
            "SELECT c.public_deck_id,v.public_version,c.added_by_count,v.snapshot_json,s.baseline_version
             FROM community_subscriptions s, community_catalog c
             JOIN community_versions v ON v.public_deck_id=c.public_deck_id
             JOIN community_authors a ON a.public_author_id=c.public_author_id
             WHERE s.user_id=$1
             AND s.public_deck_id=c.public_deck_id
             AND c.public_deck_id>$2
             AND v.public_version=c.current_version
             AND {}
             ORDER BY c.public_deck_id
             LIMIT $3",
            super::catalog::VISIBILITY
        );
        let rows = sqlx::query(&sql)
            .bind(&a.user_id)
            .bind(pos.id)
            .bind((n + 1) as i64)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let more = rows.len() > n;
        let items = rows
            .iter()
            .take(n)
            .map(|r| {
                let d = super::catalog::detail((r.get(0), r.get(1), r.get(2), r.get(3)))?;
                Ok(CommunitySubscriptionEntry {
                    has_new_version: i64::from(d.public_version) > r.get::<i64, _>(4),
                    deck: summary(d),
                })
            })
            .collect::<CoreResult<Vec<_>>>()?;
        let next_cursor = items
            .last()
            .filter(|_| more)
            .map(|i| Position::after(i.deck.public_deck_id.clone()).encode(&binding))
            .transpose()?;
        Ok(CommunitySubscriptionsPage { items, next_cursor })
    }
    async fn hidden_decks(&self, a: &AccountPrincipal, q: &CommunityListQuery) -> CoreResult<CommunityHiddenDecksPage> {
        let (public_deck_ids, next_cursor) = self.personal_list(a, q, super::moderation::Personal::Deck).await?;
        let titles = self.personal_labels(&public_deck_ids, super::moderation::Personal::Deck).await?;
        Ok(CommunityHiddenDecksPage { public_deck_ids, titles, next_cursor })
    }
    async fn blocked_authors(
        &self,
        a: &AccountPrincipal,
        q: &CommunityListQuery,
    ) -> CoreResult<CommunityBlockedAuthorsPage> {
        let (public_author_ids, next_cursor) = self.personal_list(a, q, super::moderation::Personal::Author).await?;
        let pseudonyms = self.personal_labels(&public_author_ids, super::moderation::Personal::Author).await?;
        Ok(CommunityBlockedAuthorsPage { public_author_ids, pseudonyms, next_cursor })
    }
    async fn hide(&self, a: &AccountPrincipal, q: &CommunityHide) -> CoreResult<()> {
        self.set_personal(a, super::moderation::Personal::Deck, &q.public_deck_id, q.hidden).await
    }
    async fn block(&self, a: &AccountPrincipal, q: &CommunityBlock) -> CoreResult<()> {
        self.set_personal(a, super::moderation::Personal::Author, &q.public_author_id, q.blocked).await
    }
    async fn report(&self, a: &AccountPrincipal, q: &CommunityReport) -> CoreResult<()> {
        self.submit_report(a, q).await
    }

    async fn owner_card_reports(
        &self, tenant: &str, p: &Principal, q: &CommunityListQuery,
    ) -> CoreResult<CommunityCardReportsPage> {
        self.publisher_card_reports(tenant, p, q).await
    }
}
