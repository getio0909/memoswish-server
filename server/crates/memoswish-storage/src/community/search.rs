use super::*;
use super::catalog::{self, CursorPosition, FIELDS, PROJECTION, VISIBILITY};
use crate::community::search_match::{Relevance, SearchTerm};
use std::{cmp::Reverse, collections::BTreeMap, future::poll_fn};

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct SearchPosition {
    relevance: Reverse<Relevance>,
    id: String,
}

impl CursorPosition for SearchPosition {
    fn id(&self) -> &str {
        &self.id
    }
}

impl Repo {
    pub(super) async fn search_catalog(
        &self,
        viewer: CatalogViewer<'_>,
        q: &PublicCatalogQuery,
    ) -> CoreResult<PublicCatalogPage> {
        let term = SearchTerm::parse(q.q.as_deref())?;
        let viewer = catalog::user(viewer);
        let scope = catalog::scope("catalog-search", (viewer, &term.phrase, &q.language, &q.difficulty, &q.tag))?;
        let after: Option<SearchPosition> = catalog::decode_cursor(q.cursor.as_deref(), &scope)?;
        let n = catalog::limit(q.limit)?;
        let postgres = <Db as sqlx::Database>::NAME == "PostgreSQL";
        let indexed = term.anchor.chars().count() >= 3;
        let predicate = match (postgres, indexed) {
            (true, true) => "array_to_tsvector(community_search_grams(v.snapshot_json))
                             @@ CAST(array_to_string(community_search_grams($2), ' & ') AS tsquery)",
            (true, false) => "strpos(translate(v.snapshot_json, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz'), $2) > 0",
            (false, true) => "community_search_fts MATCH $2",
            (false, false) => "instr(lower(v.snapshot_json), $2) > 0",
        };
        let anchor = if indexed && !postgres {
            format!("\"{}\"", term.anchor.replace('"', "\"\""))
        } else {
            term.anchor.clone()
        };
        let filters = catalog::filters();
        let index_join = if indexed && !postgres {
            "JOIN community_search_keys k ON k.public_deck_id=v.public_deck_id AND k.public_version=v.public_version
             JOIN community_search_fts ON community_search_fts.rowid=k.id"
        } else {
            ""
        };
        let sql = format!(
            "{FIELDS} {PROJECTION} {index_join} WHERE {VISIBILITY} AND ({predicate}) {filters}
             AND v.public_version=c.current_version"
        );
        let mut tx = self.pool().begin().await.map_err(db)?;
        if postgres {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        // 逐行读取同一次查询，只保留分页需要的前 n+1 项。
        let mut best = BTreeMap::new();
        let mut rows = sqlx::query_as::<_, catalog::Record>(&sql)
            .bind(viewer)
            .bind(&anchor)
            .bind(&q.language)
            .bind(&q.difficulty)
            .bind(&q.tag)
            .fetch(&mut *tx);
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let deck = catalog::detail(row.map_err(db)?)?;
            if let Some((relevance, evidence)) = term.evidence(&deck.snapshot) {
                let key = SearchPosition { relevance: Reverse(relevance), id: deck.public_deck_id.clone() };
                if after.as_ref().is_some_and(|cursor| &key <= cursor) {
                    continue;
                }
                let mut item = catalog::summary(deck);
                item.search_match = Some(evidence);
                best.insert(key, item);
                if best.len() > n + 1 {
                    best.pop_last();
                }
            }
        }
        drop(rows);
        tx.commit().await.map_err(db)?;
        let next_cursor = if best.len() > n {
            best.pop_last();
            best.last_key_value().map(|(key, _)| catalog::encode_cursor(key, &scope)).transpose()?
        } else {
            None
        };
        Ok(PublicCatalogPage { items: best.into_values().collect(), next_cursor })
    }
}
