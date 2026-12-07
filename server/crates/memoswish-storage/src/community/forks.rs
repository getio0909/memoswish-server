// 副本更新只写现有卡片修订、用量和副本版本。学习数据仍使用原卡 ID。
use super::*;
use memoswish_core::{content::next_revision, content_validation::validate_card, imports::PORTABLE_CARD_LIMIT};
use std::collections::HashMap;

#[derive(Clone, Serialize, Deserialize)]
struct Binding {
    card_id: String,
    revision: u32,
}

type CardMap = Vec<Option<Binding>>;

impl From<&Card> for Binding {
    fn from(card: &Card) -> Self {
        Self { card_id: card.id.clone(), revision: card.revision }
    }
}

fn notice((id, version, raw): (String, i64, String)) -> CoreResult<CommunityDeckNotice> {
    Ok(CommunityDeckNotice {
        origin: CommunityFork { public_deck_id: id, public_version: version.try_into().map_err(CoreError::internal)? },
        attribution: parse(&raw)?,
    })
}

fn has_fork_credit_digest(card: &Card) -> bool {
    card.attributes.get("community_attribution").is_some_and(serde_json::Value::is_string)
}

// 每轮只接受双向唯一的候选。
fn match_unique(
    matches: &mut [Option<usize>],
    used: &mut [bool],
    eligible: impl Fn(usize, usize) -> bool,
) {
    let mut reverse_counts = vec![0; used.len()];
    let mut unique = vec![None; matches.len()];
    for (next, _) in matches.iter().enumerate().filter(|(_, index)| index.is_none()) {
        let mut count = 0;
        for (old, _) in used.iter().enumerate().filter(|(_, taken)| !**taken) {
            if eligible(old, next) {
                reverse_counts[old] += 1;
                unique[next] = Some(old);
                count += 1;
            }
        }
        if count != 1 {
            unique[next] = None;
        }
    }
    for (next, old) in unique.into_iter().enumerate() {
        if let Some(old) = old.filter(|&i| reverse_counts[i] == 1) {
            matches[next] = Some(old);
            used[old] = true;
        }
    }
}

fn match_versions(
    old: &[PublicCardSnapshot],
    new: &[PublicCardSnapshot],
    old_ids: &[String],
    new_ids: &[String],
) -> Vec<Option<usize>> {
    let mut matches = vec![None; new.len()];
    let mut used = vec![false; old.len()];
    match_unique(&mut matches, &mut used, |i, j| old_ids.get(i).zip(new_ids.get(j)).is_some_and(|(a, b)| a == b));
    let legacy = |i, j| old_ids.get(i).is_none() || new_ids.get(j).is_none();
    match_unique(&mut matches, &mut used, |i, j| legacy(i, j) && old[i] == new[j]);
    matches
}

#[cfg(test)]
#[test]
fn legacy_matches_require_unique_equal_faces() {
    let card = |front: &str, back: &str| PublicCardSnapshot {
        front: vec![PublicBlock::Text { text: front.into() }],
        back: vec![PublicBlock::Text { text: back.into() }],
    };
    let old = [card("A", "one"), card("B", "two"), card("B", "two"), card("C", "four")];
    let new = [card("B", "two"), card("A", "changed"), card("C", "four")];
    assert_eq!(match_versions(&old, &new, &[], &[]), [None, None, Some(3)]);
    let old_ids = ["a", "b", "c", "d"].map(String::from);
    let new_ids = ["c", "b", "a"].map(String::from);
    assert_eq!(match_versions(&old, &new, &old_ids, &new_ids), [Some(2), Some(1), Some(0)]);
}

struct Projection<'a> {
    snapshot: &'a PublicDeckSnapshot,
    attribution: String,
    provenance: ContentProvenance,
    attributes: serde_json::Map<String, serde_json::Value>,
    tags: Vec<String>,
}

impl<'a> Projection<'a> {
    fn new(d: &'a PublicDeckDetail, public_base_url: Option<&str>) -> CoreResult<Self> {
        let s = &d.snapshot;
        // 短署名随卡保存；长署名由卡组的逐版记录保存。
        let attribution = PublicAttribution {
            source_url: public_base_url.map(|base| format!("{}/c/{}", base.trim_end_matches('/'), d.public_deck_id)),
            ..s.attribution.clone()
        };
        let raw = json(&attribution)?;
        let inline = raw.len() <= 8 * 1024;
        let provenance = ContentProvenance {
            method: "import".into(),
            source_id: Some(d.public_deck_id.clone()),
            source_revision: Some(d.public_version),
            attribution: if inline { s.attribution.credits.clone() } else { s.attribution.author.pseudonym.clone() },
            rights: if inline {
                format!("CC-BY-SA-4.0\n{}", s.attribution.rights_statement)
            } else {
                "CC-BY-SA-4.0".into()
            },
            ..Default::default()
        };
        memoswish_core::content_lifecycle::validate_provenance(&provenance)?;
        let attributes = serde_json::Map::from_iter([
            (
                "community_attribution".into(),
                if inline {
                    serde_json::to_value(&attribution).map_err(CoreError::internal)?
                } else {
                    sha256_hex(raw.as_bytes()).into()
                },
            ),
            (
                "community_origin".into(),
                serde_json::json!({"public_deck_id": d.public_deck_id, "public_version": d.public_version}),
            ),
        ]);
        // 长标签列表保留在卡组，避免逐卡复制耗尽便携包预算。
        let inline_tags = json(&s.tags)?.len() * s.cards.len() <= memoswish_core::imports::IMPORT_CONTENT_BYTES / 2;
        Ok(Self {
            snapshot: s,
            attribution: raw,
            provenance,
            attributes,
            tags: if inline_tags { s.tags.clone() } else { vec![] },
        })
    }

    fn card(&self, index: usize, deck: &str, now: chrono::DateTime<Utc>) -> CoreResult<Card> {
        let source = &self.snapshot.cards[index];
        let card = Card {
            id: new_id(),
            deck_id: deck.into(),
            revision: 1,
            template: "basic".into(),
            language: self.snapshot.language.clone(),
            front: private_face(&source.front, &self.snapshot.title)?,
            back: private_face(&source.back, "")?,
            tags: self.tags.clone(),
            content: Some(ContentMetadata {
                observed_generation: None,
                publication: "published".into(),
                provenance: self.provenance.clone(),
            }),
            attributes: self.attributes.clone(),
            tts: None,
            bgm: None,
            ducking: Default::default(),
            visual: Default::default(),
            created_at: now,
            updated_at: now,
        };
        validate_card(&card)?;
        Ok(card)
    }
}

impl Repo {
    pub(crate) async fn fork_notices_tx(
        tx: &mut Tx<'_>, tenant: &str, deck: &str,
    ) -> CoreResult<Vec<CommunityDeckNotice>> {
        let rows = sqlx::query_as(
            "SELECT public_deck_id,public_version,attribution_json FROM community_forks WHERE tenant_id=$1 AND deck_id=$2
             UNION ALL
             SELECT public_deck_id,public_version,attribution_json FROM community_fork_updates WHERE tenant_id=$1 AND deck_id=$2
             ORDER BY public_version DESC",
        )
        .bind(tenant)
        .bind(deck)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
        rows.into_iter().map(notice).collect()
    }

    pub(crate) async fn fork_export_notices_tx(
        tx: &mut Tx<'_>, tenant: &str, deck: &str, cards: &[Card],
    ) -> CoreResult<Vec<CommunityDeckNotice>> {
        Self::fork_card_notices_tx(tx, tenant, deck, cards.iter(), false).await
    }

    pub(crate) async fn copy_moved_card_notice_tx(
        tx: &mut Tx<'_>, tenant: &str, source: &str, card: &Card,
    ) -> CoreResult<()> {
        if source == card.deck_id || !has_fork_credit_digest(card) {
            return Ok(());
        }
        let cards = std::slice::from_ref(card);
        let (primary, imported) = Self::stored_deck_notices_tx(tx, tenant, source).await?;
        let versions = Self::fork_export_notices_tx(tx, tenant, source, cards).await?;
        let copied = referenced_deck_notices(None, primary.into_iter().chain(versions), imported, cards)?;
        if copied.is_empty() {
            return Ok(());
        }
        // 与卡片移动共用写事务，保留目标卡组已有的首要通知和其他来源。
        let (primary, mut notices) = Self::stored_deck_notices_tx(tx, tenant, &card.deck_id).await?;
        for (digest, notice) in copied {
            let stored = notices.entry(digest).or_insert_with(|| CommunityAttributionNotice {
                origins: vec![],
                attribution: notice.attribution,
            });
            for origin in notice.origins {
                if !stored.origins.contains(&origin) {
                    stored.origins.push(origin);
                }
            }
        }
        sqlx::query("UPDATE decks SET community_notice=$1 WHERE tenant_id=$2 AND id=$3")
            .bind(Self::encode_deck_notices(primary, notices)?)
            .bind(tenant)
            .bind(&card.deck_id)
            .execute(&mut **tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn fork_card_notices_tx<'a>(
        tx: &mut Tx<'_>, tenant: &str, deck: &str, cards: impl Iterator<Item = &'a Card>,
        historical_only: bool,
    ) -> CoreResult<Vec<CommunityDeckNotice>> {
        // 只读取卡片摘要引用的版本。
        let versions: HashSet<_> = cards
            .filter(|card| has_fork_credit_digest(card))
            .filter_map(|card| card.attributes.get("community_origin")?.get("public_version")?.as_u64())
            .filter_map(|v| u32::try_from(v).ok().map(i64::from))
            .collect();
        if versions.is_empty() {
            return Ok(vec![]);
        }
        let mut query = sqlx::QueryBuilder::<Db>::new(
            "SELECT public_deck_id,public_version,attribution_json FROM (
                SELECT public_deck_id,public_version,attribution_json FROM community_forks WHERE tenant_id=",
        );
        query.push_bind(tenant).push(" AND deck_id=").push_bind(deck);
        query.push(" UNION ALL SELECT public_deck_id,public_version,attribution_json FROM community_fork_updates WHERE tenant_id=")
            .push_bind(tenant).push(" AND deck_id=").push_bind(deck);
        query.push(") notices WHERE public_version IN (");
        let mut binds = query.separated(",");
        for version in versions {
            binds.push_bind(version);
        }
        query.push(")");
        if historical_only {
            query.push(" AND public_version < (SELECT MAX(public_version) FROM community_fork_updates WHERE tenant_id=")
                .push_bind(tenant).push(" AND deck_id=").push_bind(deck).push(")");
        }
        query.build_query_as().fetch_all(&mut **tx).await.map_err(db)?.into_iter().map(notice).collect()
    }

    pub(crate) async fn hydrate_historical_fork_credits(&self, tenant: &str, cards: &mut [Card]) -> CoreResult<()> {
        if !cards.iter().any(has_fork_credit_digest) {
            return Ok(());
        }
        let mut tx = self.pool().begin().await.map_err(db)?;
        Self::hydrate_historical_fork_credits_tx(&mut tx, tenant, cards.iter_mut()).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    pub(crate) async fn hydrate_historical_fork_credits_tx<'a>(
        tx: &mut Tx<'_>, tenant: &str, cards: impl Iterator<Item = &'a mut Card>,
    ) -> CoreResult<()> {
        let mut decks = HashMap::<String, Vec<&mut Card>>::new();
        for card in cards.filter(|card| has_fork_credit_digest(card)) {
            decks.entry(card.deck_id.clone()).or_default().push(card);
        }
        for (deck, mut cards) in decks {
            let (_, imported) = Self::stored_deck_notices_tx(tx, tenant, &deck).await?;
            for card in &mut cards {
                memoswish_core::community::hydrate_deck_credit(&imported, card)?;
            }
            let notices = Self::fork_card_notices_tx(tx, tenant, &deck, cards.iter().map(|c| &**c), true).await?;
            for notice in notices {
                let origin = serde_json::to_value(&notice.origin).map_err(CoreError::internal)?;
                // 旧客户端需要卡片内的完整旧版署名，校验通过后只改写响应。
                for card in cards.iter_mut().filter(|card| card.attributes.get("community_origin") == Some(&origin)) {
                    export_deck_notice(Some(&notice), std::slice::from_mut(*card))?;
                }
            }
        }
        Ok(())
    }

    pub(super) async fn find_fork(
        &self, tenant: &str, p: &Principal, id: &str, deck: Option<&str>,
    ) -> CoreResult<Option<CommunityForkReceipt>> {
        let mut tx = self.community_workspace(tenant, p, Access::Profile).await?;
        Self::visible_detail(&mut tx, CatalogViewer::Account { user_id: &p.user_id }, id, None)
            .await?
            .ok_or_else(missing)?;
        let row: Option<(String, i64)> = sqlx::query_as(
            "SELECT f.deck_id,f.public_version FROM community_forks f JOIN decks d ON d.tenant_id=f.tenant_id AND d.id=f.deck_id
             WHERE f.tenant_id=$1 AND f.public_deck_id=$2 AND (CAST($3 AS TEXT) IS NULL OR f.deck_id=$3)
             UNION ALL
             SELECT deck_id,public_version FROM community_fork_updates
             WHERE tenant_id=$1 AND public_deck_id=$2 AND (CAST($3 AS TEXT) IS NULL OR deck_id=$3)
             ORDER BY public_version DESC, deck_id LIMIT 1",
        )
        .bind(tenant)
        .bind(id)
        .bind(deck)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        row.map(|(deck_id, version)| {
            Ok(CommunityForkReceipt { public_deck_id: id.into(), public_version: version.try_into().map_err(CoreError::internal)?, deck_id })
        }).transpose()
    }

    pub(super) async fn measure_fork_writes(
        tx: &mut Tx<'_>, tenant: &str, count: i64, limit: Option<i64>,
    ) -> CoreResult<()> {
        if count == 0 {
            return Ok(());
        }
        let now = Self::asset_now(tx).await?;
        let period = chrono::DateTime::from_timestamp_millis(now)
            .ok_or_else(|| CoreError::internal("invalid database clock"))?
            .format("%Y-%m")
            .to_string();
        Self::try_usage_tx(tx, tenant, "card_writes", &period, count, limit)
            .await?
            .ok_or_else(|| CoreError::QuotaExceeded("card_writes monthly limit reached".into()))?;
        Ok(())
    }

    async fn insert_copy_card(tx: &mut Tx<'_>, tenant: &str, card: &Card) -> CoreResult<()> {
        sqlx::query(
            "INSERT INTO cards(id,tenant_id,deck_id,template,revision,body,created_at,updated_at)
             VALUES($1,$2,$3,$4,1,$5,$6,$6)",
        )
        .bind(&card.id)
        .bind(tenant)
        .bind(&card.deck_id)
        .bind(&card.template)
        .bind(Json(card))
        .bind(card.created_at)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(())
    }

    pub(super) async fn copy_snapshot(
        tx: &mut Tx<'_>, tenant: &str, d: &PublicDeckDetail, public_base_url: Option<&str>,
    ) -> CoreResult<String> {
        let deck = new_id();
        let s = &d.snapshot;
        let now = Utc::now();
        let projection = Projection::new(d, public_base_url)?;
        sqlx::query(
            "INSERT INTO decks(id,tenant_id,title,description,language,tags,created_at)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(&deck)
        .bind(tenant)
        .bind(&s.title)
        .bind(&s.description)
        .bind(&s.language)
        .bind(Json(&s.tags))
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        let mut map: CardMap = Vec::with_capacity(s.cards.len());
        for i in 0..s.cards.len() {
            let card = projection.card(i, &deck, now)?;
            Self::insert_copy_card(tx, tenant, &card).await?;
            map.push(Some(Binding::from(&card)));
        }
        sqlx::query(
            "INSERT INTO community_forks(tenant_id,public_deck_id,public_version,deck_id,attribution_json,card_map_json)
             VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(tenant)
        .bind(&d.public_deck_id)
        .bind(i64::from(d.public_version))
        .bind(&deck)
        .bind(projection.attribution)
        .bind(json(&map)?)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(deck)
    }
}

// 已有提案是旧版本的私有稳定身份来源，源账户擦除后自然退回卡面匹配。
async fn source_ids(tx: &mut Tx<'_>, id: &str, version: u32, len: usize) -> CoreResult<Vec<String>> {
    let receipt = if <Db as sqlx::Database>::NAME == "PostgreSQL" { "CAST(p.receipt_json AS JSONB)" } else { "p.receipt_json" };
    let sql = format!(
        "SELECT p.canonical_json FROM community_source_decks s
         JOIN community_proposals p ON p.tenant_id=s.tenant_id AND p.status='approved'
         WHERE s.public_deck_id=$1 AND {receipt}->>'public_deck_id'=$1
         AND CAST({receipt}->>'public_version' AS TEXT)=$2 LIMIT 1"
    );
    let raw: Option<String> = sqlx::query_scalar(&sql)
        .bind(id)
        .bind(version.to_string())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    let Some(raw) = raw else { return Ok(vec![]) };
    let proposal: CanonicalCommunityProposal = parse(&raw)?;
    let ids: Vec<_> = proposal.cards.into_iter().map(|r| r.card_id).collect();
    if ids.len() == len && ids.iter().collect::<HashSet<_>>().len() == len {
        Ok(ids)
    } else {
        Ok(vec![])
    }
}

async fn clean_card(tx: &mut Tx<'_>, tenant: &str, deck: &str, binding: &Binding) -> CoreResult<Option<Card>> {
    let card = Repo::author_current(tx, tenant, &binding.card_id).await?;
    Ok(card.filter(|c| c.deck_id == deck && c.revision == binding.revision && memoswish_core::content_lifecycle::published(c)))
}

async fn write_revision(tx: &mut Tx<'_>, tenant: &str, mut card: Card, old_revision: u32) -> CoreResult<Binding> {
    card.revision = next_revision(None, old_revision)?;
    let changed = sqlx::query(
        "UPDATE cards SET revision=$3,body=$4,updated_at=$5
         WHERE tenant_id=$1 AND id=$2 AND revision=$6",
    )
    .bind(tenant)
    .bind(&card.id)
    .bind(i64::from(card.revision))
    .bind(Json(&card))
    .bind(card.updated_at)
    .bind(i64::from(old_revision))
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    if changed.rows_affected() != 1 {
        return Err(CoreError::Conflict("fork card revision changed".into()));
    }
    Ok(Binding::from(&card))
}

impl Repo {
    pub(super) async fn apply_fork_update(
        &self, tenant: &str, p: &Principal, q: &CommunityForkUpdate, limit: Option<i64>,
        public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkUpdateReceipt> {
        let mut tx = self.community_workspace(tenant, p, Access::ForkUpdate).await?;
        let deck = &q.deck_id;
        let id = &q.public_deck_id;
        let target = Self::visible_detail(
            &mut tx,
            CatalogViewer::Account { user_id: &p.user_id },
            id,
            Some(q.public_version),
        ).await?.ok_or_else(missing)?;
        let (version, raw_map): (i64, Option<String>) = sqlx::query_as(
            "SELECT f.public_version,f.card_map_json FROM community_forks f
             JOIN decks d ON d.tenant_id=f.tenant_id AND d.id=f.deck_id
             WHERE f.tenant_id=$1 AND f.deck_id=$2 AND f.public_deck_id=$3
             UNION ALL
             SELECT public_version,card_map_json FROM community_fork_updates
             WHERE tenant_id=$1 AND deck_id=$2 AND public_deck_id=$3
             ORDER BY public_version DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(deck)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(missing)?;
        let version = u32::try_from(version).map_err(CoreError::internal)?;
        if q.public_version <= version {
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT receipt_json FROM community_fork_updates
                 WHERE tenant_id=$1 AND deck_id=$2 AND public_version=$3 AND public_deck_id=$4",
            )
            .bind(tenant)
            .bind(deck)
            .bind(i64::from(q.public_version))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
            let receipt = parse(raw.as_deref().ok_or_else(changed)?)?;
            Self::advance_subscription(&mut tx, &p.user_id, &CommunityFork {
                public_deck_id: id.clone(), public_version: q.public_version,
            }).await?;
            tx.commit().await.map_err(db)?;
            return Ok(receipt);
        }

        // 仅用于比对的旧版可已下架，响应只暴露新版回执及计数。
        let previous: String = sqlx::query_scalar(
            "SELECT snapshot_json FROM community_versions WHERE public_deck_id=$1 AND public_version=$2",
        )
        .bind(id)
        .bind(i64::from(version))
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let previous: PublicDeckSnapshot = parse(&previous)?;
        let mut prior: CardMap = match raw_map {
            Some(raw) => parse(&raw)?,
            // 旧副本没有服务端卡片映射，卡片属性与历史正文不能证明其属于副本。
            None => vec![None; previous.cards.len()],
        };
        if prior.len() != previous.cards.len() {
            return Err(CoreError::internal("invalid community fork card map"));
        }
        let old_ids = source_ids(&mut tx, id, version, previous.cards.len()).await?;
        let new_ids = source_ids(&mut tx, id, q.public_version, target.snapshot.cards.len()).await?;
        let matches = match_versions(&previous.cards, &target.snapshot.cards, &old_ids, &new_ids);
        let projection = Projection::new(&target, public_base_url)?;
        let mut receipt = CommunityForkUpdateReceipt {
            deck_id: deck.clone(), public_deck_id: id.clone(), public_version: q.public_version,
            updated: 0, added: 0, archived: 0, kept_local: 0,
        };
        let now = Utc::now();
        let mut map = Vec::with_capacity(matches.len());
        for (index, previous_index) in matches.into_iter().enumerate() {
            let desired = projection.card(index, deck, now)?;
            let Some(binding) = previous_index.and_then(|i| prior[i].take()) else {
                Self::insert_copy_card(&mut tx, tenant, &desired).await?;
                receipt.added += 1;
                map.push(Some(Binding::from(&desired)));
                continue;
            };
            let Some(mut card) = clean_card(&mut tx, tenant, deck, &binding).await? else {
                receipt.kept_local += 1;
                map.push(Some(binding));
                continue;
            };
            if card.front == desired.front && card.back == desired.back && card.language == desired.language
                && card.tags == desired.tags
            {
                map.push(Some(binding));
                continue;
            }
            let revision = card.revision;
            card.front = desired.front;
            card.back = desired.back;
            card.language = desired.language;
            card.tags = desired.tags;
            card.content = desired.content;
            card.attributes = desired.attributes;
            card.updated_at = now;
            map.push(Some(write_revision(&mut tx, tenant, card, revision).await?));
            receipt.updated += 1;
        }
        for binding in prior.iter().flatten() {
            let Some(mut card) = clean_card(&mut tx, tenant, deck, binding).await? else {
                receipt.kept_local += 1;
                continue;
            };
            let revision = card.revision;
            // 仅社区归档保留了从刷流移除的卡及可见的历史。编辑器可重新发布。
            card.content.as_mut().ok_or_else(|| CoreError::internal("fork card metadata missing"))?.publication = "archived".into();
            card.updated_at = now;
            write_revision(&mut tx, tenant, card, revision).await?;
            receipt.archived += 1;
        }
        // 含归档的包只会更大；过滤归档仍超限时回滚本次更新。
        let exportable: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM (
                SELECT 1 FROM cards WHERE tenant_id=$1 AND deck_id=$2
                    AND publication IS DISTINCT FROM 'archived' LIMIT $3
             ) exportable",
        )
        .bind(tenant)
        .bind(deck)
        .bind(PORTABLE_CARD_LIMIT + 1)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if exportable > PORTABLE_CARD_LIMIT {
            return Err(CoreError::invalid(FORK_UPDATE_EXPORT_LIMIT_MESSAGE));
        }
        let writes = i64::from(receipt.updated) + i64::from(receipt.added);
        Self::measure_fork_writes(&mut tx, tenant, writes, limit).await?;
        sqlx::query(
            "INSERT INTO community_fork_updates(tenant_id,deck_id,public_deck_id,public_version,attribution_json,card_map_json,receipt_json)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(tenant)
        .bind(deck)
        .bind(id)
        .bind(i64::from(q.public_version))
        .bind(projection.attribution)
        .bind(json(&map)?)
        .bind(json(&receipt)?)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        Self::advance_subscription(&mut tx, &p.user_id, &CommunityFork {
            public_deck_id: id.clone(), public_version: q.public_version,
        }).await?;
        tx.commit().await.map_err(db)?;
        Ok(receipt)
    }
}
