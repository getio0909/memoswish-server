// 公开读取集中在这里。目录和复制事务共享同一可见性条件。
use super::*;

pub(super) const PROJECTION: &str = "FROM community_catalog c
 JOIN community_authors a ON a.public_author_id=c.public_author_id
 JOIN community_versions v ON v.public_deck_id=c.public_deck_id
";
pub(super) const VISIBILITY:&str="c.visibility='published' AND c.taken_down=0 AND v.taken_down=0 AND a.banned=0
 AND NOT EXISTS (SELECT 1 FROM community_hidden_decks h WHERE h.user_id=$1 AND h.public_deck_id=c.public_deck_id)
 AND NOT EXISTS (SELECT 1 FROM community_blocked_authors b WHERE b.user_id=$1 AND b.public_author_id=c.public_author_id)";
pub(super) const FIELDS: &str = "SELECT c.public_deck_id,v.public_version,c.added_by_count,v.snapshot_json";
pub(super) type Record = (String, i64, i64, String);
pub(super) fn detail((public_deck_id, version, added, snapshot): Record) -> CoreResult<PublicDeckDetail> {
    let public_version = version.try_into().map_err(CoreError::internal)?;
    let mut snapshot = parse(&snapshot)?;
    memoswish_core::pronunciation::render_snapshot_recordings(&mut snapshot, &public_deck_id, public_version);
    Ok(PublicDeckDetail {
        public_deck_id,
        public_version,
        added_by_count: added.try_into().map_err(CoreError::internal)?,
        snapshot,
    })
}
pub(super) fn summary(d: PublicDeckDetail) -> PublicDeckSummary {
    let s = d.snapshot;
    PublicDeckSummary {
        public_deck_id: d.public_deck_id,
        public_version: d.public_version,
        title: s.title,
        description: s.description,
        tags: s.tags,
        language: s.language,
        difficulty: s.difficulty,
        author: s.attribution.author,
        card_count: s.cards.len() as u32,
        added_by_count: d.added_by_count,
        search_match: None,
    }
}
pub(super) fn user(viewer: CatalogViewer<'_>) -> Option<&str> {
    match viewer {
        CatalogViewer::Anonymous => None,
        CatalogViewer::Account { user_id } => Some(user_id),
    }
}
pub(super) fn limit(n: Option<u32>) -> CoreResult<usize> {
    let n = n.unwrap_or(20);
    if !(1..=50).contains(&n) {
        return Err(CoreError::invalid("community limit must be in 1..=50"));
    }
    Ok(n as usize)
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Position {
    pub id: String,
    pub(super) version: u32,
    pub(super) index: usize,
}
impl Position {
    pub fn after(id: String) -> Self {
        Self { id, ..Default::default() }
    }
    pub fn decode(raw: Option<&str>, scope: &str) -> CoreResult<Self> {
        decode_cursor(raw, scope).map(Option::unwrap_or_default)
    }
    pub fn encode(&self, scope: &str) -> CoreResult<String> {
        encode_cursor(self, scope)
    }
}

pub(super) fn decode_cursor<T: DeserializeOwned + CursorPosition>(raw: Option<&str>, scope: &str) -> CoreResult<Option<T>> {
        let Some(raw) = raw else { return Ok(None) };
        let invalid = || CoreError::invalid("invalid community cursor");
        if raw.len() > 1024 {
            return Err(invalid());
        }
        let bytes = hex::decode(raw).map_err(|_| invalid())?;
        let (binding, p): (String, T) = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if binding != scope || p.id().is_empty() {
            return Err(invalid());
        }
        Ok(Some(p))
}
pub(super) fn encode_cursor(position: &impl Serialize, scope: &str) -> CoreResult<String> {
    Ok(hex::encode(json(&(scope, position))?))
}
pub(super) trait CursorPosition {
    fn id(&self) -> &str;
}
impl CursorPosition for Position {
    fn id(&self) -> &str {
        &self.id
    }
}
pub(super) fn scope(kind: &str, data: impl Serialize) -> CoreResult<String> {
    Ok(sha256_hex(json(&(kind, data))?.as_bytes()))
}

pub(super) fn filters() -> &'static str {
    if <Db as sqlx::Database>::NAME == "PostgreSQL" {
        " AND (CAST($3 AS TEXT) IS NULL OR CAST(v.snapshot_json AS JSONB)->>'language'=$3)
 AND (CAST($4 AS TEXT) IS NULL OR CAST(v.snapshot_json AS JSONB)->>'difficulty'=$4)
 AND (CAST($5 AS TEXT) IS NULL OR (CAST(v.snapshot_json AS JSONB)->'tags') ? $5)"
    } else {
        " AND ($3 IS NULL OR json_extract(v.snapshot_json,'$.language')=$3)
 AND ($4 IS NULL OR json_extract(v.snapshot_json,'$.difficulty')=$4)
 AND ($5 IS NULL OR EXISTS (SELECT 1 FROM json_each(v.snapshot_json,'$.tags') WHERE value=$5))"
    }
}

impl Repo {
    /// 持有生命周期事务的复制、审批与后续治理适配器共享此读取边界。
    pub(crate) async fn visible_detail(
        tx: &mut Tx<'_>,
        viewer: CatalogViewer<'_>,
        id: &str,
        version: Option<u32>,
    ) -> CoreResult<Option<PublicDeckDetail>> {
        Self::visible_version(tx, viewer, id, version, false).await
    }

    pub(super) async fn visible_version(
        tx: &mut Tx<'_>, viewer: CatalogViewer<'_>, id: &str, version: Option<u32>, for_feed: bool,
    ) -> CoreResult<Option<PublicDeckDetail>> {
        let eligibility = if for_feed {
            format!("AND v.public_version=c.current_version AND (({}) OR ({}))", super::feed::FOLLOWED, super::feed::UNADDED)
        } else {
            String::new()
        };
        let sql = format!(
            "{FIELDS} {PROJECTION} WHERE {VISIBILITY} AND c.public_deck_id=$2 AND v.public_version=COALESCE($3,c.current_version) {eligibility}"
        );
        sqlx::query_as::<_, Record>(&sql)
            .bind(user(viewer))
            .bind(id)
            .bind(version.map(i64::from))
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .map(detail)
            .transpose()
    }
}
#[async_trait]
impl PublicCatalogRepo for Repo {
    async fn list(&self, account: &AccountPrincipal, q: &PublicCatalogQuery) -> CoreResult<PublicCatalogPage> {
        if q.q.is_some() {
            return self.search(CatalogViewer::Account { user_id: &account.user_id }, q).await;
        }
        let scope = scope("catalog", (&account.user_id, &q.language, &q.difficulty, &q.tag))?;
        let pos = Position::decode(q.cursor.as_deref(), &scope)?;
        let n = limit(q.limit)?;
        let filter = filters();
        let sql = format!(
            "{FIELDS} {PROJECTION} WHERE {VISIBILITY} AND v.public_version=c.current_version AND c.public_deck_id>$2 {filter} ORDER BY c.public_deck_id LIMIT $6"
        );
        let rows = sqlx::query_as::<_, Record>(&sql)
            .bind(&account.user_id)
            .bind(pos.id)
            .bind(&q.language)
            .bind(&q.difficulty)
            .bind(&q.tag)
            .bind((n + 1) as i64)
            .fetch_all(self.pool())
            .await
            .map_err(db)?;
        let more = rows.len() > n;
        let items = rows.into_iter().take(n).map(|r| detail(r).map(summary)).collect::<CoreResult<Vec<_>>>()?;
        let next_cursor = items
            .last()
            .filter(|_| more)
            .map(|i| Position::after(i.public_deck_id.clone()).encode(&scope))
            .transpose()?;
        Ok(PublicCatalogPage { items, next_cursor })
    }
    async fn search(&self, viewer: CatalogViewer<'_>, q: &PublicCatalogQuery) -> CoreResult<PublicCatalogPage> {
        self.search_catalog(viewer, q).await
    }
    async fn detail(
        &self,
        viewer: CatalogViewer<'_>,
        id: &str,
        version: Option<u32>,
    ) -> CoreResult<Option<PublicDeckDetail>> {
        let mut tx = self.pool().begin().await.map_err(db)?;
        Self::visible_detail(&mut tx, viewer, id, version).await
    }
    async fn previews(
        &self,
        viewer: CatalogViewer<'_>,
        cursor: Option<&str>,
        count: u32,
    ) -> CoreResult<AnonymousCommunityFeed> {
        let n = limit(Some(count))?;
        let scope = scope("previews", user(viewer))?;
        let pos = Position::decode(cursor, &scope)?;
        let sql = format!(
            "{FIELDS} {PROJECTION} WHERE {VISIBILITY} AND v.public_version=c.current_version AND c.public_deck_id>=$2 ORDER BY c.public_deck_id LIMIT $3"
        );
        let rows = sqlx::query_as::<_, Record>(&sql)
            .bind(user(viewer))
            .bind(&pos.id)
            .bind((n + 2) as i64)
            .fetch_all(self.pool())
            .await
            .map_err(db)?;
        let mut items = Vec::new();
        for row in rows {
            let d = detail(row)?;
            let start = if d.public_deck_id == pos.id && d.public_version == pos.version { pos.index } else { 0 };
            for index in start..d.snapshot.cards.len() {
                if items.len() == n {
                    let next = Position { id: d.public_deck_id, version: d.public_version, index }.encode(&scope)?;
                    return Ok(AnonymousCommunityFeed { items, next_cursor: Some(next) });
                }
                items.push(CommunityPreview {
                    public_deck_id: d.public_deck_id.clone(),
                    public_version: d.public_version,
                    card_index: index as u32,
                    snapshot: d.snapshot.clone(),
                    delivery_id: (),
                });
            }
        }
        Ok(AnonymousCommunityFeed { items, next_cursor: None })
    }
}
