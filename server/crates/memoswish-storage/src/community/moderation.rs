// 个人选择与运营操作均在生命周期事务中处理，与复制、审批和擦除串行。
use super::catalog::{Position, limit, scope};
use super::{publication::{Access, report_source_ids}, *};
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

fn card_report_parts(q: &CommunityReport) -> CoreResult<(&str, &str)> {
    let category = q.reason.as_str();
    if !matches!(category, "incorrect_content" | "unclear" | "licence_attribution"
        | "copyright" | "privacy" | "abuse" | "spam" | "unsafe" | "other")
    {
        return Err(CoreError::invalid("invalid card report reason"));
    }
    let note = q.note.as_deref().unwrap_or("");
    if note.chars().count() > 500 || note.chars().any(char::is_control) {
        return Err(CoreError::invalid("report note must contain at most 500 printable characters"));
    }
    Ok((category, note.trim()))
}

fn snapshot_card(snapshot: &PublicDeckSnapshot, index: usize) -> CoreResult<PublicCardSnapshot> {
    snapshot.cards.get(index).cloned().ok_or_else(missing)
}

fn canonical_report_card(mut card: PublicCardSnapshot) -> PublicCardSnapshot {
    for block in card.front.iter_mut().chain(&mut card.back) {
        if let Some(asset) = block.pronunciation_audio_mut() {
            // 录音摘要标识内容，交付信息不参与举报判定。
            asset.key.clear();
            asset.url.clear();
            asset.mime.clear();
            asset.bytes = 0;
        }
    }
    card
}

struct ReportRevision {
    snapshot: PublicDeckSnapshot,
    source_ids: Vec<String>,
}

impl ReportRevision {
    async fn load(tx: &mut Tx<'_>, id: &str, version: u32, snapshot: PublicDeckSnapshot) -> CoreResult<Self> {
        let source_ids = report_source_ids(tx, id, version, snapshot.cards.len()).await?;
        Ok(Self { snapshot, source_ids })
    }

    fn resolves(&self, older: &Self, index: usize, category: &str) -> bool {
        let Some(source_id) = older.source_ids.get(index) else { return false };
        let Some(next) = self.source_ids.iter().position(|id| id == source_id) else { return false };
        match category {
            "incorrect_content" | "unclear" => {
                canonical_report_card(older.snapshot.cards[index].clone())
                    != canonical_report_card(self.snapshot.cards[next].clone())
            }
            "licence_attribution" => {
                let old = &older.snapshot.attribution;
                let new = &self.snapshot.attribution;
                (&old.license, &old.credits, &old.sources, &old.rights_statement)
                    != (&new.license, &new.credits, &new.sources, &new.rights_statement)
            }
            _ => false,
        }
    }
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

    /// 从仍公开的最新版本读取卡组标题或作者笔名；已下架或撤回的条目不返回名称。
    pub(super) async fn personal_labels(
        &self,
        ids: &[String],
        kind: Personal,
    ) -> CoreResult<std::collections::BTreeMap<String, String>> {
        let (_, key, _) = kind.relation();
        let mut labels = std::collections::BTreeMap::new();
        for id in ids {
            let snapshot: Option<String> = sqlx::query_scalar(&format!(
                "SELECT v.snapshot_json FROM community_catalog c JOIN community_versions v ON v.public_deck_id=c.public_deck_id AND v.public_version=c.current_version WHERE c.{key}=$1 AND c.visibility='published' AND c.taken_down=0 ORDER BY v.published_at_ms DESC LIMIT 1"
            ))
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .map_err(db)?;
            if let Some(snapshot) = snapshot {
                let snapshot: PublicDeckSnapshot = serde_json::from_str(&snapshot).map_err(CoreError::internal)?;
                let label = match kind {
                    Personal::Deck => snapshot.title,
                    Personal::Author => snapshot.attribution.author.pseudonym,
                };
                labels.insert(id.clone(), label);
            }
        }
        Ok(labels)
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
        let mut tx = self.community_account(a).await?;
        let (category, text, index) = match q.card_id.as_deref() {
            Some(id) => {
                let (category, text) = card_report_parts(q)?;
                let index = CommunityCardTarget::card_index(id)
                    .and_then(|i| i64::try_from(i).ok())
                    .ok_or_else(|| CoreError::invalid("invalid public card id"))?;
                (category, text, index)
            }
            None if q.note.is_none() => {
                let (category, text) = report_parts(&q.reason)?;
                (category, text, -1)
            }
            None => return Err(CoreError::invalid("report note requires a card id")),
        };
        let viewer = CatalogViewer::Account { user_id: &a.user_id };
        let detail = Self::visible_detail(&mut tx, viewer, &q.public_deck_id, Some(q.public_version))
            .await?.ok_or_else(missing)?;
        let mut resolved = None;
        if let Ok(index) = usize::try_from(index) {
            if detail.snapshot.cards.get(index).is_none() {
                return Err(missing());
            }
            // 到达较晚的举报仍绑定原版。若当前公开版已有可核实的修订，则记录该版。
            if matches!(category, "incorrect_content" | "unclear" | "licence_attribution")
                && let Some(current) = Self::visible_detail(&mut tx, viewer, &q.public_deck_id, None).await?
                && current.public_version > q.public_version
            {
                let old = ReportRevision::load(&mut tx, &q.public_deck_id, q.public_version, detail.snapshot).await?;
                let new = ReportRevision::load(&mut tx, &q.public_deck_id, current.public_version, current.snapshot).await?;
                resolved = new.resolves(&old, index, category).then_some(i64::from(current.public_version));
            }
        }
        sqlx::query("INSERT INTO community_reports(report_id,user_id,public_deck_id,public_version,category,reason,
            created_at_ms,card_index,resolved_in_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
            ON CONFLICT(user_id,public_deck_id,public_version,card_index) DO NOTHING")
            .bind(new_id()).bind(&a.user_id).bind(&q.public_deck_id).bind(i64::from(q.public_version))
            .bind(category).bind(text).bind(Self::asset_now(&mut tx).await?).bind(index).bind(resolved)
            .execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    pub(super) async fn resolve_changed_card_reports(
        tx: &mut Tx<'_>,
        id: &str,
        version: u32,
        snapshot: &PublicDeckSnapshot,
        cards: &[CommunitySourceCard],
    ) -> CoreResult<()> {
        let groups: Vec<(i64, i64, String)> = sqlx::query_as(
            "SELECT DISTINCT public_version,card_index,category FROM community_reports
             WHERE public_deck_id=$1 AND public_version<$2 AND card_index>=0 AND resolved_in_version IS NULL
             AND category IN ('incorrect_content','unclear','licence_attribution')
             ORDER BY public_version,card_index,category",
        )
        .bind(id).bind(i64::from(version)).fetch_all(&mut **tx).await.map_err(db)?;
        if groups.is_empty() {
            return Ok(());
        }
        let current = ReportRevision {
            snapshot: snapshot.clone(),
            source_ids: cards.iter().map(|card| card.card_id.clone()).collect(),
        };
        let mut old = None;
        for (old_version, index, category) in groups {
            if old.as_ref().is_none_or(|(previous, _)| *previous != old_version) {
                let raw: String = sqlx::query_scalar(
                    "SELECT snapshot_json FROM community_versions WHERE public_deck_id=$1 AND public_version=$2",
                )
                .bind(id).bind(old_version).fetch_one(&mut **tx).await.map_err(db)?;
                let revision = ReportRevision::load(
                    tx, id, old_version.try_into().map_err(CoreError::internal)?, parse(&raw)?,
                ).await?;
                old = Some((old_version, revision));
            }
            if old.as_ref().is_some_and(|(_, revision)| current.resolves(revision, index as usize, &category)) {
                sqlx::query(
                    "UPDATE community_reports SET resolved_in_version=$5
                     WHERE public_deck_id=$1 AND public_version=$2 AND card_index=$3 AND category=$4
                     AND resolved_in_version IS NULL",
                )
                .bind(id).bind(old_version).bind(index).bind(category).bind(i64::from(version))
                .execute(&mut **tx).await.map_err(db)?;
            }
        }
        Ok(())
    }

    pub(super) async fn publisher_card_reports(
        &self, tenant: &str, p: &Principal, q: &CommunityListQuery,
    ) -> CoreResult<CommunityCardReportsPage> {
        let n = limit(q.limit)?;
        let binding = scope("owner-card-reports", (tenant, &p.user_id))?;
        let pos = Position::decode(q.cursor.as_deref(), &binding)?;
        let mut tx = self.community_workspace(tenant, p, Access::OwnerReports).await?;
        let rows = sqlx::query(
            "WITH groups AS (
                SELECT r.public_deck_id,r.public_version,r.card_index
                FROM community_source_decks s
                JOIN community_catalog c ON c.public_deck_id=s.public_deck_id
                JOIN community_author_bindings b ON b.public_author_id=c.public_author_id
                JOIN community_reports r ON r.public_deck_id=s.public_deck_id
                WHERE s.tenant_id=$1 AND b.tenant_id=$1 AND b.user_id=$2 AND c.visibility!='tombstone'
                  AND r.card_index>=0 AND r.resolved_in_version IS NULL
                  AND (r.public_deck_id,r.public_version,r.card_index)>($3,$4,$5)
                GROUP BY r.public_deck_id,r.public_version,r.card_index
                ORDER BY r.public_deck_id,r.public_version,r.card_index LIMIT $6
            ), counts AS (
                SELECT g.public_deck_id,g.public_version,g.card_index,r.category,COUNT(*) AS reports
                FROM groups g JOIN community_reports r
                  ON r.public_deck_id=g.public_deck_id AND r.public_version=g.public_version AND r.card_index=g.card_index
                WHERE r.resolved_in_version IS NULL
                GROUP BY g.public_deck_id,g.public_version,g.card_index,r.category
            )
            SELECT c.public_deck_id,c.public_version,c.card_index,c.category,c.reports,v.snapshot_json
            FROM counts c JOIN community_versions v
              ON v.public_deck_id=c.public_deck_id AND v.public_version=c.public_version
            ORDER BY c.public_deck_id,c.public_version,c.card_index,c.category",
        )
        .bind(tenant).bind(&p.user_id).bind(pos.id).bind(i64::from(pos.version)).bind(pos.index as i64)
        .bind((n+1) as i64).fetch_all(&mut *tx).await.map_err(db)?;
        let mut groups: Vec<CommunityCardReportGroup> = Vec::new();
        for row in rows {
            let id: String = row.get(0);
            let version: u32 = row.get::<i64, _>(1).try_into().map_err(CoreError::internal)?;
            let index: usize = row.get::<i64, _>(2).try_into().map_err(CoreError::internal)?;
            let target = CommunityCardTarget {
                public_deck_id: id, public_version: version, card_id: CommunityCardTarget::card_id(index),
            };
            if groups.last().is_none_or(|group| group.target != target) {
                let snapshot = snapshot_card(&parse(&row.get::<String, _>(5))?, index)?;
                groups.push(CommunityCardReportGroup { target, snapshot, categories: Default::default() });
            }
            let count = row.get::<i64, _>(4).try_into().map_err(CoreError::internal)?;
            groups.last_mut().expect("report group was inserted").categories.insert(row.get(3), count);
        }
        let next_cursor = if groups.len() > n {
            groups.truncate(n);
            let target = &groups[n-1].target;
            Some(Position {
                id: target.public_deck_id.clone(), version: target.public_version,
                index: CommunityCardTarget::card_index(&target.card_id).expect("generated card id"),
            }.encode(&binding)?)
        } else { None };
        tx.commit().await.map_err(db)?;
        Ok(CommunityCardReportsPage { groups, next_cursor })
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
        let rows = sqlx::query("SELECT r.report_id,r.user_id,r.public_deck_id,r.public_version,r.category,r.reason,r.created_at_ms,b.user_id,
            r.card_index,r.resolved_in_version,v.snapshot_json
            FROM community_reports r JOIN community_catalog c ON c.public_deck_id=r.public_deck_id
            LEFT JOIN community_author_bindings b ON b.public_author_id=c.public_author_id
            JOIN community_versions v ON v.public_deck_id=r.public_deck_id AND v.public_version=r.public_version
            WHERE r.report_id>$1 ORDER BY r.report_id LIMIT $2")
            .bind(after.unwrap_or("")).bind(n as i64).fetch_all(&mut *tx).await.map_err(db)?;
        let reports = rows
            .iter()
            .map(|r| {
                let index = usize::try_from(r.get::<i64, _>(8)).ok();
                let category: String = r.get(4);
                let text: String = r.get(5);
                let card_snapshot = index.map(|i| snapshot_card(&parse(&r.get::<String, _>(10))?, i)).transpose()?;
                Ok(ModerationReport {
                    report_id: r.get(0),
                    reporter_user_id: r.get(1),
                    publisher_user_id: r.get(7),
                    category: category.clone(),
                    report: CommunityReport {
                        public_deck_id: r.get(2),
                        public_version: r.get::<i64, _>(3).try_into().map_err(CoreError::internal)?,
                        reason: if index.is_some() { category } else { text.clone() },
                        card_id: index.map(CommunityCardTarget::card_id),
                        note: (index.is_some() && !text.is_empty()).then_some(text),
                    },
                    created_at_ms: r.get(6),
                    card_snapshot,
                    resolved_in_version: r.get::<Option<i64>, _>(9).map(u32::try_from).transpose().map_err(CoreError::internal)?,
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
