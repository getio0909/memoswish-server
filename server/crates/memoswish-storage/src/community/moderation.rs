// 个人选择与运营操作均在生命周期事务中处理，与复制、审批和擦除串行。
use super::catalog::{Position, limit, scope};
use super::*;
use sqlx::Acquire;

#[derive(Clone, Copy)]
pub(super) enum Personal {
    Deck,
    Author,
}

impl Personal {
    fn relation(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Deck => ("community_hidden_decks", "public_deck_id", "community_catalog"),
            Self::Author => ("community_blocked_authors", "public_author_id", "community_authors"),
        }
    }
}

struct Audit<'a> {
    action: &'static str,
    target: &'a str,
    version: Option<u32>,
    reason: &'a str,
}

impl Audit<'_> {
    async fn append(&self, tx: &mut Tx<'_>, operator: &AccountPrincipal, result: &str) -> CoreResult<()> {
        sqlx::query(
            "INSERT INTO community_moderation_audit
            (audit_id,operator_user_id,action,target_id,public_version,reason,result,created_at_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(new_id())
        .bind(&operator.user_id)
        .bind(self.action)
        .bind(self.target)
        .bind(self.version.map(i64::from))
        .bind(self.reason)
        .bind(result)
        .bind(Repo::asset_now(tx).await?)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(())
    }
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 500 && !value.chars().any(char::is_control)
}

fn report_parts(reason: &str) -> CoreResult<(&str, &str)> {
    if reason.chars().any(char::is_control) {
        return Err(CoreError::invalid("invalid report reason"));
    }
    let reason = reason.trim();
    let (prefix, text) = reason.split_once(':').unwrap_or((reason, ""));
    let (category, text) = match prefix {
        "copyright" | "privacy" | "abuse" | "spam" | "unsafe" | "other" => (prefix, text.trim()),
        _ => ("other", reason),
    };
    if reason.is_empty() || text.chars().count() > 500 {
        return Err(CoreError::invalid("invalid report reason"));
    }
    Ok((category, text))
}

impl Repo {
    pub(super) async fn personal_list(
        &self,
        a: &AccountPrincipal,
        q: &CommunityListQuery,
        kind: Personal,
    ) -> CoreResult<(Vec<String>, Option<String>)> {
        let (table, key, _) = kind.relation();
        let n = limit(q.limit)?;
        let binding = scope(table, &a.user_id)?;
        let pos = Position::decode(q.cursor.as_deref(), &binding)?;
        let mut tx = self.community_account(a).await?;
        let mut ids: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT {key} FROM {table} WHERE user_id=$1 AND {key}>$2 ORDER BY {key} LIMIT $3"
        ))
        .bind(&a.user_id)
        .bind(pos.id)
        .bind((n + 1) as i64)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let next = if ids.len() > n {
            ids.truncate(n);
            Some(Position::after(ids[n - 1].clone()).encode(&binding)?)
        } else {
            None
        };
        Ok((ids, next))
    }

    pub(super) async fn set_personal(
        &self,
        a: &AccountPrincipal,
        kind: Personal,
        id: &str,
        enabled: bool,
    ) -> CoreResult<()> {
        let (table, key, source) = kind.relation();
        let mut tx = self.community_account(a).await?;
        if enabled {
            let exists: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {source} WHERE {key}=$1"))
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
            if exists == 0 {
                return Err(missing());
            }
            sqlx::query(&format!("INSERT INTO {table}(user_id,{key}) VALUES($1,$2) ON CONFLICT DO NOTHING"))
                .bind(&a.user_id)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        } else {
            sqlx::query(&format!("DELETE FROM {table} WHERE user_id=$1 AND {key}=$2"))
                .bind(&a.user_id)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }

    pub(super) async fn submit_report(&self, a: &AccountPrincipal, q: &CommunityReport) -> CoreResult<()> {
        let (category, text) = report_parts(&q.reason)?;
        let mut tx = self.community_account(a).await?;
        Self::visible_detail(
            &mut tx,
            CatalogViewer::Account { user_id: &a.user_id },
            &q.public_deck_id,
            Some(q.public_version),
        )
        .await?
        .ok_or_else(missing)?;
        sqlx::query("INSERT INTO community_reports(report_id,user_id,public_deck_id,public_version,category,reason,created_at_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(user_id,public_deck_id,public_version) DO NOTHING")
            .bind(new_id()).bind(&a.user_id).bind(&q.public_deck_id).bind(i64::from(q.public_version))
            .bind(category).bind(text).bind(Self::asset_now(&mut tx).await?).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    pub(crate) async fn check_account_ban(tx: &mut Tx<'_>, user: &str) -> CoreResult<()> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM community_bans WHERE user_id=$1 AND kind='account'")
            .bind(user)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
        if count != 0 {
            return Err(CoreError::Forbidden("account suspended".into()));
        }
        Ok(())
    }

    async fn apply_moderation(tx: &mut Tx<'_>, action: &ModerationAction) -> CoreResult<()> {
        use ModerationAction::*;
        match action {
            TakeDown { public_deck_id, expected_version } | Restore { public_deck_id, expected_version } => {
                let n = sqlx::query(
                    "UPDATE community_versions SET taken_down=$3 WHERE public_deck_id=$1 AND public_version=$2
                    AND EXISTS (SELECT 1 FROM community_catalog WHERE public_deck_id=$1 AND visibility='published')",
                )
                .bind(public_deck_id)
                .bind(i64::from(*expected_version))
                .bind(i32::from(matches!(action, TakeDown { .. })))
                .execute(&mut **tx)
                .await
                .map_err(db)?
                .rows_affected();
                if n != 1 {
                    return Err(missing());
                }
            }
            Unpublish { public_deck_id, expected_version } => {
                let n = sqlx::query(
                    "UPDATE community_catalog SET visibility='unpublished' WHERE public_deck_id=$1
                    AND current_version=$2 AND visibility='published'",
                )
                .bind(public_deck_id)
                .bind(i64::from(*expected_version))
                .execute(&mut **tx)
                .await
                .map_err(db)?
                .rows_affected();
                if n != 1 {
                    return Err(changed());
                }
            }
            BanPublication { user_id } | BanAccount { user_id } | LiftBan { user_id } => {
                let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id=$1")
                    .bind(user_id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(db)?;
                if exists != 1 {
                    return Err(missing());
                }
                let banned = !matches!(action, LiftBan { .. });
                if banned {
                    let kind = if matches!(action, BanAccount { .. }) { "account" } else { "publication" };
                    sqlx::query(
                        "INSERT INTO community_bans(user_id,kind) VALUES($1,$2)
                        ON CONFLICT(user_id) DO UPDATE SET kind=excluded.kind WHERE community_bans.kind!='account'",
                    )
                    .bind(user_id)
                    .bind(kind)
                    .execute(&mut **tx)
                    .await
                    .map_err(db)?;
                    sqlx::query(
                        "UPDATE community_proposals SET status='rejected' WHERE user_id=$1 AND status='pending'",
                    )
                    .bind(user_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(db)?;
                    if kind == "account" {
                        sqlx::query("UPDATE oauth_grants SET revoked=1 WHERE user_id=$1")
                            .bind(user_id)
                            .execute(&mut **tx)
                            .await
                            .map_err(db)?;
                        sqlx::query("DELETE FROM auth_browser_sessions WHERE user_id=$1")
                            .bind(user_id)
                            .execute(&mut **tx)
                            .await
                            .map_err(db)?;
                    }
                } else {
                    sqlx::query("DELETE FROM community_bans WHERE user_id=$1")
                        .bind(user_id)
                        .execute(&mut **tx)
                        .await
                        .map_err(db)?;
                }
                sqlx::query(
                    "UPDATE community_authors SET banned=$2 WHERE public_author_id IN
                    (SELECT public_author_id FROM community_author_bindings WHERE user_id=$1)",
                )
                .bind(user_id)
                .bind(i32::from(banned))
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl CommunityModerationRepo for Repo {
    async fn reports(
        &self,
        operator: &CommunityOperator,
        after: Option<&str>,
        count: u32,
    ) -> CoreResult<Vec<ModerationReport>> {
        let operator = operator.account();
        let mut tx = self.community_account(operator).await?;
        let audit = Audit { action: "list-reports", target: "reports", version: None, reason: "report review" };
        let n = match limit(Some(count)) {
            Ok(n) => n,
            Err(err) => {
                audit.append(&mut tx, operator, err.code()).await?;
                tx.commit().await.map_err(db)?;
                return Err(err);
            }
        };
        let rows = sqlx::query("SELECT r.report_id,r.user_id,r.public_deck_id,r.public_version,r.category,r.reason,r.created_at_ms,b.user_id
            FROM community_reports r JOIN community_catalog c ON c.public_deck_id=r.public_deck_id
            LEFT JOIN community_author_bindings b ON b.public_author_id=c.public_author_id
            WHERE r.report_id>$1 ORDER BY r.report_id LIMIT $2")
            .bind(after.unwrap_or("")).bind(n as i64).fetch_all(&mut *tx).await.map_err(db)?;
        let reports = rows
            .iter()
            .map(|r| {
                Ok(ModerationReport {
                    report_id: r.get(0),
                    reporter_user_id: r.get(1),
                    publisher_user_id: r.get(7),
                    category: r.get(4),
                    report: CommunityReport {
                        public_deck_id: r.get(2),
                        public_version: r.get::<i64, _>(3).try_into().map_err(CoreError::internal)?,
                        reason: r.get(5),
                    },
                    created_at_ms: r.get(6),
                })
            })
            .collect::<CoreResult<Vec<_>>>()?;
        audit.append(&mut tx, operator, "ok").await?;
        tx.commit().await.map_err(db)?;
        Ok(reports)
    }

    async fn moderate(&self, operator: &CommunityOperator, action: &ModerationAction, reason: &str) -> CoreResult<()> {
        use ModerationAction::*;
        let (name, target, version) = match action {
            TakeDown { public_deck_id, expected_version } => ("hide", public_deck_id, Some(*expected_version)),
            Restore { public_deck_id, expected_version } => ("restore", public_deck_id, Some(*expected_version)),
            Unpublish { public_deck_id, expected_version } => ("unpublish", public_deck_id, Some(*expected_version)),
            BanPublication { user_id } => ("ban-publish", user_id, None),
            BanAccount { user_id } => ("ban-account", user_id, None),
            LiftBan { user_id } => ("lift-ban", user_id, None),
        };
        let operator = operator.account();
        let mut tx = self.community_account(operator).await?;
        let valid = valid_text(reason);
        let audit =
            Audit { action: name, target, version, reason: if valid { reason.trim() } else { "invalid reason" } };
        let result = if !valid {
            Err(CoreError::invalid("moderation reason must contain 1 to 500 printable characters"))
        } else if matches!(action, BanAccount { user_id } if user_id == &operator.user_id) {
            Err(CoreError::Forbidden("operators cannot suspend their own account".into()))
        } else {
            let mut savepoint = tx.begin().await.map_err(db)?;
            let outcome = Self::apply_moderation(&mut savepoint, action).await;
            if outcome.is_ok() {
                savepoint.commit().await.map_err(db)?;
            } else {
                savepoint.rollback().await.map_err(db)?;
            }
            outcome
        };
        audit.append(&mut tx, operator, result.as_ref().err().map_or("ok", CoreError::code)).await?;
        tx.commit().await.map_err(db)?;
        result
    }
}
