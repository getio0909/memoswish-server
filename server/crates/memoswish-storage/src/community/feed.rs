// 在学习事务的注册锁内选出公开引用，回执重放只恢复仍可见的原版本。
use super::catalog::{PROJECTION, VISIBILITY};
use super::*;
use memoswish_core::repo::{FeedIssuanceRequest, PreviewRef};
use std::collections::{HashMap, HashSet};

pub(super) const FOLLOWED: &str = "EXISTS (SELECT 1 FROM community_subscriptions s WHERE s.user_id=$1
    AND s.public_deck_id=c.public_deck_id AND s.baseline_version<v.public_version)";
const SUBSCRIBED: &str = "EXISTS (SELECT 1 FROM community_subscriptions s WHERE s.user_id=$1
    AND s.public_deck_id=c.public_deck_id)";
pub(super) const UNADDED: &str = "NOT EXISTS (SELECT 1 FROM community_additions a WHERE a.user_id=$1
    AND a.public_deck_id=c.public_deck_id)";

fn pg() -> bool {
    <Db as sqlx::Database>::NAME == "PostgreSQL"
}

impl Repo {
    async fn feed_community_allowed(tx: &mut Tx<'_>, p: &Principal, req: &FeedIssuanceRequest) -> CoreResult<bool> {
        if req.community_languages.is_none() || req.query.deck_id.is_some() {
            return Ok(false);
        }
        let excluded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM (
            SELECT user_id FROM account_feed_preferences WHERE user_id=$1 AND only_own_knowledge=1
            UNION ALL SELECT user_id FROM community_bans WHERE user_id=$1 AND kind='account') excluded",
        )
        .bind(&p.user_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        Ok(excluded == 0)
    }

    pub(crate) async fn last_preview_credit(
        tx: &mut Tx<'_>,
        p: &Principal,
        session: &str,
        revision: i64,
    ) -> CoreResult<usize> {
        if revision == 0 {
            return Ok(0);
        }
        let credit =
            if pg() { "CAST(page::jsonb->'mix'->>'credit' AS BIGINT)" } else { "json_extract(page,'$.mix.credit')" };
        let sql = format!(
            "SELECT {credit} FROM feed_page_receipts WHERE tenant_id=$1 AND user_id=$2 AND session_id=$3 AND revision=$4"
        );
        let credit: i64 = sqlx::query_scalar(&sql)
            .bind(&p.tenant_id)
            .bind(&p.user_id)
            .bind(session)
            .bind(revision)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
        credit.try_into().map_err(CoreError::internal)
    }

    async fn recent_previews(tx: &mut Tx<'_>, user: &str, now: i64) -> CoreResult<HashSet<PreviewRef>> {
        // 只读本账户一天内发出的公开引用；重放不会延长抑制窗口。
        let (refs, issued, count) = if pg() {
            (
                "CAST(page::jsonb->'mix'->'previews' AS TEXT)",
                "CAST(page::jsonb->'mix'->>'issued_ms' AS BIGINT)",
                "jsonb_array_length(page::jsonb->'mix'->'previews')",
            )
        } else {
            (
                "json_extract(page,'$.mix.previews')",
                "json_extract(page,'$.mix.issued_ms')",
                "json_array_length(page,'$.mix.previews')",
            )
        };
        let sql = format!(
            "SELECT {refs} FROM feed_page_receipts WHERE user_id=$1 AND context LIKE '[\"community\",%' AND {issued}>$2 AND {count}>0"
        );
        let rows: Vec<String> = sqlx::query_scalar(&sql)
            .bind(user)
            .bind(now - crate::feed_issuance::SESSION_LIFETIME_MS)
            .fetch_all(&mut **tx)
            .await
            .map_err(db)?;
        let mut seen = HashSet::new();
        for row in rows {
            seen.extend(parse::<Vec<(usize, PreviewRef)>>(&row)?.into_iter().map(|(_, r)| r));
        }
        Ok(seen)
    }

    pub(crate) async fn feed_preview_candidates(
        tx: &mut Tx<'_>,
        p: &Principal,
        req: &FeedIssuanceRequest,
        now: i64,
    ) -> CoreResult<Vec<PreviewRef>> {
        let Some(languages) = &req.community_languages else { return Ok(vec![]) };
        if !Self::feed_community_allowed(tx, p, req).await? {
            return Ok(vec![]);
        }
        let seen = Self::recent_previews(tx, &p.user_id, now).await?;
        let (lang, accepted, excluded, card_count) = if pg() {
            (
                "LOWER(v.snapshot_json::jsonb->>'language')",
                "jsonb_array_elements_text(CAST($2 AS JSONB)) AS langs(value)",
                "jsonb_array_elements_text(CAST($3 AS JSONB)) AS langs(value)",
                "CAST(jsonb_array_length(v.snapshot_json::jsonb->'cards') AS BIGINT)",
            )
        } else {
            (
                "lower(json_extract(v.snapshot_json,'$.language'))",
                "json_each($2) AS langs",
                "json_each($3) AS langs",
                "json_array_length(v.snapshot_json,'$.cards')",
            )
        };
        // 比较主要语言，数据库参数只接受有限长的 ASCII 字母。
        let preferred = req
            .query
            .preferred_community_language
            .as_deref()
            .and_then(|tag| tag.split('-').next())
            .filter(|tag| (1..=8).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphabetic()))
            .map(str::to_ascii_lowercase);
        let matches = format!("{lang}=langs.value OR {lang} LIKE langs.value || '-%'");
        let sql = format!(
            "SELECT c.public_deck_id,v.public_version,{card_count} {PROJECTION}
            WHERE {VISIBILITY} AND v.public_version=c.current_version AND (({FOLLOWED}) OR (({UNADDED})
            AND ((
                EXISTS (SELECT 1 FROM {accepted} WHERE langs.value='*' OR {matches})
                AND NOT EXISTS (SELECT 1 FROM {excluded} WHERE {matches})
            ) OR ($4 IS NOT NULL AND ({SUBSCRIBED})))))
            ORDER BY CASE
                WHEN {FOLLOWED} THEN 0
                WHEN $4 IS NOT NULL AND ({SUBSCRIBED}) THEN 1
                WHEN {lang}=$4 OR {lang} LIKE $4 || '-%' THEN 2
                ELSE 3
            END,v.published_at_ms DESC,c.public_deck_id LIMIT $5"
        );
        let n = req.query.limit.unwrap_or(50).clamp(1, 50) as usize;
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(&sql)
            .bind(&p.user_id)
            .bind(json(&languages.accepted)?)
            .bind(json(&languages.excluded)?)
            .bind(preferred)
            .bind((seen.len() + n) as i64)
            .fetch_all(&mut **tx)
            .await
            .map_err(db)?;
        let mut result = Vec::new();
        for (id, version, count) in rows {
            let public_version = version.try_into().map_err(CoreError::internal)?;
            for card_index in 0..u32::try_from(count).map_err(CoreError::internal)? {
                let r = PreviewRef { public_deck_id: id.clone(), public_version, card_index };
                if !seen.contains(&r) {
                    result.push(r);
                    if result.len() == n {
                        return Ok(result);
                    }
                }
            }
        }
        Ok(result)
    }

    pub(crate) async fn resolve_feed_previews(
        tx: &mut Tx<'_>,
        p: &Principal,
        req: &FeedIssuanceRequest,
        refs: &[(usize, PreviewRef)],
    ) -> CoreResult<Vec<(usize, CommunityPreview)>> {
        if refs.is_empty() || !Self::feed_community_allowed(tx, p, req).await? {
            return Ok(vec![]);
        }
        let mut snapshots = HashMap::new();
        let mut result = vec![];
        for (after, r) in refs {
            let key = (&r.public_deck_id, r.public_version);
            if let std::collections::hash_map::Entry::Vacant(entry) = snapshots.entry(key) {
                let detail = Self::visible_version(
                    tx,
                    CatalogViewer::Account { user_id: &p.user_id },
                    &r.public_deck_id,
                    Some(r.public_version),
                    true,
                )
                .await?;
                entry.insert(detail.map(|d| d.snapshot));
            }
            if let Some(snapshot) = &snapshots[&key] {
                result.push((
                    *after,
                    CommunityPreview {
                        public_deck_id: r.public_deck_id.clone(),
                        public_version: r.public_version,
                        card_index: r.card_index,
                        snapshot: snapshot.clone(),
                        delivery_id: (),
                    },
                ));
            }
        }
        Ok(result)
    }
}
