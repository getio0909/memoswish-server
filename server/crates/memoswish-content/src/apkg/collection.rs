//! 只读内存数据库与固定模式查询：旧版把笔记类型存成 JSON，新版存在各自的表里。

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use memoswish_core::{CoreError, CoreResult};
use serde::Deserialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteOwnedBuf};
use sqlx::{Connection, Row, SqliteConnection};

use memoswish_protocol::CardProgress;
use prost::Message;

use super::schedule::{self, Schedule};
use super::{ApkgLimits, invalid};

/// 新版 `notetypes.config` 里只需要类别：1 为 Cloze。
#[derive(Message)]
struct NotetypeConfig {
    #[prost(int32, tag = "1")]
    kind: i32,
}
/// 新版 `templates.config` 里只需要正反面模板。
#[derive(Message)]
struct TemplateConfig {
    #[prost(string, tag = "1")]
    qfmt: String,
    #[prost(string, tag = "2")]
    afmt: String,
}

#[derive(Debug, Deserialize)]
pub struct Field {
    pub name: String,
    pub ord: usize,
}
#[derive(Debug, Deserialize)]
pub struct Template {
    pub ord: u32,
    pub qfmt: String,
    pub afmt: String,
}
#[derive(Debug, Deserialize)]
pub struct Model {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: u8,
    pub flds: Vec<Field>,
    pub tmpls: Vec<Template>,
}
#[derive(Debug, Deserialize)]
pub struct SourceDeck {
    pub name: String,
}
pub struct Note {
    pub id: i64,
    pub mid: i64,
    pub guid: String,
    pub tags: String,
    pub fields: Vec<String>,
}
pub struct SourceCard {
    pub id: i64,
    pub nid: i64,
    pub did: i64,
    pub odid: i64,
    pub ord: u32,
    /// 包含学习记录时才有；新卡和没有记录的包为空。
    pub progress: Option<CardProgress>,
}
pub struct Collection {
    pub models: BTreeMap<String, Model>,
    pub decks: BTreeMap<String, SourceDeck>,
    pub notes: BTreeMap<i64, Note>,
    pub cards: Vec<SourceCard>,
}

pub(super) async fn open_read_only(bytes: &[u8]) -> CoreResult<SqliteConnection> {
    if !bytes.starts_with(b"SQLite format 3\0") || bytes.len() < 100 {
        return Err(CoreError::invalid("collection is not a SQLite database"));
    }
    if bytes[18] != 1 || bytes[19] != 1 {
        return Err(CoreError::invalid("WAL collections are unsupported"));
    }
    // 只在进程私有内存中读取选定集合，不落盘，因此不存在可被攻击者配对的旁路文件。
    // 连接与反序列化均只读，禁止共享缓存和 WAL；不可变输入由连接独占持有。
    let opts = SqliteConnectOptions::new()
        .in_memory(true)
        .shared_cache(false)
        .read_only(true)
        .immutable(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Memory)
        .pragma("trusted_schema", "OFF")
        .pragma("query_only", "ON")
        .pragma("temp_store", "MEMORY")
        .pragma("cache_size", "-2048");
    let mut conn = SqliteConnection::connect_with(&opts).await.map_err(CoreError::internal)?;
    conn.deserialize(None, SqliteOwnedBuf::try_from(bytes).map_err(invalid)?, true).await.map_err(invalid)?;
    Ok(conn)
}

#[cfg(test)]
pub async fn read(bytes: &[u8]) -> CoreResult<Collection> {
    read_budget(bytes, false, crate::processing::WorkBudget::default(), Utc::now()).await
}

pub async fn read_budget(
    bytes: &[u8],
    modern: bool,
    budget: crate::processing::WorkBudget,
    now: DateTime<Utc>,
) -> CoreResult<Collection> {
    budget.charge(0)?;
    let mut conn = open_read_only(bytes).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut ticks = 0u32;
    let sql_budget = budget.clone();
    conn.lock_handle().await.map_err(invalid)?.set_progress_handler(1000, move || {
        ticks += 1;
        ticks <= 100_000 && Instant::now() < deadline && sql_budget.charge(1000).is_ok()
    });
    // 直接 PRAGMA 不会被同名用户表遮蔽，必须在读取任何集合值之前验证真实表。
    let tables = sqlx::query("PRAGMA main.table_list").fetch_all(&mut conn).await.map_err(invalid)?;
    let mut card_columns = HashSet::new();
    let mut has_reviews = false;
    for (table, inspect, needed) in [
        ("col", "PRAGMA main.table_xinfo(col)", true),
        ("notes", "PRAGMA main.table_xinfo(notes)", true),
        ("cards", "PRAGMA main.table_xinfo(cards)", true),
        ("revlog", "PRAGMA main.table_xinfo(revlog)", false),
        ("notetypes", "PRAGMA main.table_xinfo(notetypes)", modern),
        ("fields", "PRAGMA main.table_xinfo(fields)", modern),
        ("templates", "PRAGMA main.table_xinfo(templates)", modern),
        ("decks", "PRAGMA main.table_xinfo(decks)", modern),
    ] {
        let Some(row) = tables.iter().find(|row| {
            row.get::<String, _>("schema") == "main" && row.get::<String, _>("name").eq_ignore_ascii_case(table)
        }) else {
            if needed {
                return Err(CoreError::invalid(format!("collection has no {table} table")));
            }
            continue;
        };
        let kind: String = row.try_get("type").map_err(invalid)?;
        if kind != "table" {
            return Err(CoreError::invalid("collection requires ordinary col, notes and cards tables"));
        }
        let columns = sqlx::query(inspect).fetch_all(&mut conn).await.map_err(invalid)?;
        for column in columns {
            let hidden: i64 = column.try_get("hidden").map_err(invalid)?;
            if hidden != 0 {
                return Err(CoreError::invalid("generated or hidden collection columns are unsupported"));
            }
            if table == "cards" {
                card_columns.insert(column.try_get::<String, _>("name").map_err(invalid)?.to_ascii_lowercase());
            }
        }
        has_reviews |= table == "revlog";
    }
    let trigger = sqlx::query(
        "SELECT 1 FROM main.sqlite_schema WHERE type = 'trigger' AND lower(tbl_name) IN ('col', 'notes', 'cards', 'revlog', 'notetypes', 'fields', 'templates', 'decks') LIMIT 1",
    )
    .fetch_optional(&mut conn)
    .await
    .map_err(invalid)?;
    if trigger.is_some() {
        return Err(CoreError::invalid("triggers on collection tables are unsupported"));
    }
    let (mut models, decks) = if modern { modern_types(&mut conn).await? } else { legacy_types(&mut conn).await? };
    // 只检查用到的笔记类型；集合里其余的类型与这次导入无关。
    let used: Vec<i64> =
        sqlx::query_scalar("SELECT DISTINCT mid FROM main.notes NOT INDEXED WHERE typeof(mid) = 'integer'")
            .fetch_all(&mut conn)
            .await
            .map_err(invalid)?;
    let used: HashSet<_> = used.iter().map(i64::to_string).collect();
    models.retain(|id, _| used.contains(id));
    if models.len() > 500 || decks.len() > 5000 {
        return Err(CoreError::invalid("invalid note type or deck count"));
    }
    for model in models.values() {
        let ords: HashSet<_> = model.flds.iter().map(|f| f.ord).collect();
        let names: HashSet<_> = model.flds.iter().map(|f| &f.name).collect();
        let templates: HashSet<_> = model.tmpls.iter().map(|t| t.ord).collect();
        if model.kind > 1
            || model.flds.is_empty()
            || model.flds.len() > 64
            || ords.len() != model.flds.len()
            || names.len() != model.flds.len()
            || model.flds.iter().any(|f| f.ord >= model.flds.len() || f.name.is_empty())
            || model.tmpls.is_empty()
            || model.tmpls.len() > 64
            || templates.len() != model.tmpls.len()
        {
            return Err(CoreError::invalid(format!("unsupported or malformed note type `{}`", model.name)));
        }
    }
    let oversized = sqlx::query(
        "SELECT 1 FROM main.notes NOT INDEXED WHERE typeof(id) != 'integer' OR typeof(mid) != 'integer'
         OR typeof(guid) != 'text' OR typeof(tags) != 'text' OR typeof(flds) != 'text'
         OR length(CAST(guid AS BLOB)) > ? OR length(CAST(tags AS BLOB)) > ?
         OR length(CAST(flds AS BLOB)) > ? LIMIT 1",
    )
    .bind(ApkgLimits::FIELD as i64)
    .bind(ApkgLimits::FIELD as i64)
    .bind((64 * ApkgLimits::FIELD + 63) as i64)
    .fetch_optional(&mut conn)
    .await
    .map_err(invalid)?;
    if oversized.is_some() {
        return Err(CoreError::invalid("invalid note column type or byte length"));
    }
    let rows = sqlx::query("SELECT id, mid, guid, tags, flds FROM main.notes NOT INDEXED LIMIT ?")
        .bind(ApkgLimits::FILE_CARDS as i64 + 1)
        .fetch_all(&mut conn)
        .await
        .map_err(invalid)?;
    if rows.len() > ApkgLimits::FILE_CARDS {
        return Err(CoreError::invalid(memoswish_core::imports::ANKI_TOO_MANY));
    }
    let mut notes = BTreeMap::new();
    for row in rows {
        budget.charge(1)?;
        let id: i64 = row.try_get("id").map_err(invalid)?;
        let mid: i64 = row.try_get("mid").map_err(invalid)?;
        let flds: String = row.try_get("flds").map_err(invalid)?;
        let fields: Vec<String> = flds.split('\x1f').map(str::to_string).collect();
        let model =
            models.get(&mid.to_string()).ok_or_else(|| CoreError::invalid("note references missing note type"))?;
        if id <= 0 || mid <= 0 || fields.len() != model.flds.len() || fields.iter().any(|f| f.len() > ApkgLimits::FIELD)
        {
            return Err(CoreError::invalid("invalid note ID, field count or field size"));
        }
        let note = Note {
            id,
            mid,
            guid: row.try_get("guid").map_err(invalid)?,
            tags: row.try_get("tags").map_err(invalid)?,
            fields,
        };
        if notes.insert(id, note).is_some() {
            return Err(CoreError::invalid("duplicate note ID"));
        }
    }
    let invalid_types = sqlx::query(
        "SELECT 1 FROM main.cards NOT INDEXED WHERE typeof(id) != 'integer' OR typeof(nid) != 'integer'
         OR typeof(did) != 'integer' OR typeof(odid) != 'integer' OR typeof(ord) != 'integer' LIMIT 1",
    )
    .fetch_optional(&mut conn)
    .await
    .map_err(invalid)?;
    if invalid_types.is_some() {
        return Err(CoreError::invalid("card columns must contain integers"));
    }
    let scheduled = ["type", "queue", "due", "odue", "ivl", "factor", "reps", "lapses", "data"]
        .iter()
        .all(|c| card_columns.contains(*c));
    let mut reviewed =
        if scheduled && has_reviews { schedule::last_reviews(&mut conn).await? } else { BTreeMap::new() };
    let created = if scheduled { schedule::created(&mut conn).await? } else { None };
    let query =
        if scheduled { schedule::CARDS } else { "SELECT id, nid, did, odid, ord FROM main.cards NOT INDEXED LIMIT ?" };
    let rows =
        sqlx::query(query).bind(ApkgLimits::FILE_CARDS as i64 + 1).fetch_all(&mut conn).await.map_err(invalid)?;
    if rows.len() > ApkgLimits::FILE_CARDS {
        return Err(CoreError::invalid(memoswish_core::imports::ANKI_TOO_MANY));
    }
    let mut ids = HashSet::new();
    let mut cards = Vec::new();
    for row in rows {
        budget.charge(1)?;
        let id: i64 = row.try_get("id").map_err(invalid)?;
        let card = SourceCard {
            progress: match (scheduled, created) {
                (true, Some(created)) => Schedule::read(&row)?.progress(id, created, reviewed.remove(&id), now),
                _ => None,
            },
            id,
            nid: row.try_get("nid").map_err(invalid)?,
            did: row.try_get("did").map_err(invalid)?,
            odid: row.try_get("odid").map_err(invalid)?,
            ord: row.try_get("ord").map_err(invalid)?,
        };
        if card.id <= 0 || card.did <= 0 || card.odid < 0 || !ids.insert(card.id) || !notes.contains_key(&card.nid) {
            return Err(CoreError::invalid("invalid card ID or note reference"));
        }
        cards.push(card);
    }
    // 分次导入时每次都重新读取，顺序须固定。
    cards.sort_unstable_by_key(|card| card.id);
    Ok(Collection { models, decks, notes, cards })
}

type NoteTypes = (BTreeMap<String, Model>, BTreeMap<String, SourceDeck>);

async fn legacy_types(conn: &mut SqliteConnection) -> CoreResult<NoteTypes> {
    // SQLx 0.8 没有安全的 sqlite3_limit 接口。只扫描已验证的非生成真实列，
    // 先在 SQL 内检查类型与字节长度，再把有界值交给 SQLx，避免视图表达式与超大值分配。
    let oversized = sqlx::query(
        "SELECT 1 FROM main.col NOT INDEXED WHERE typeof(models) != 'text' OR typeof(decks) != 'text'
         OR length(CAST(models AS BLOB)) + length(CAST(decks AS BLOB)) > ? LIMIT 1",
    )
    .bind(ApkgLimits::MANIFEST as i64)
    .fetch_optional(&mut *conn)
    .await
    .map_err(invalid)?;
    if oversized.is_some() {
        return Err(CoreError::invalid("collection metadata must be text within 1 MiB"));
    }
    let rows = sqlx::query("SELECT models, decks FROM main.col NOT INDEXED LIMIT 2")
        .fetch_all(&mut *conn)
        .await
        .map_err(invalid)?;
    if rows.len() != 1 {
        return Err(CoreError::invalid("collection must have exactly one col row"));
    }
    let models_json: String = rows[0].try_get("models").map_err(invalid)?;
    let decks_json: String = rows[0].try_get("decks").map_err(invalid)?;
    if models_json.len() + decks_json.len() > ApkgLimits::MANIFEST {
        return Err(CoreError::invalid("collection metadata exceeds 1 MiB"));
    }
    let models: BTreeMap<String, Model> = serde_json::from_str(&models_json).map_err(invalid)?;
    let decks: BTreeMap<String, SourceDeck> = serde_json::from_str(&decks_json).map_err(invalid)?;
    Ok((models, decks))
}

/// 新版表的名称列用 Anki 自带的 `unicase` 排序规则，这里不排序也不比较，因此不需要注册它。
async fn modern_types(conn: &mut SqliteConnection) -> CoreResult<NoteTypes> {
    let oversized = sqlx::query(
        "SELECT 1 WHERE (SELECT coalesce(sum(length(CAST(name AS BLOB)) + length(CAST(config AS BLOB))), 0) FROM main.notetypes NOT INDEXED)
         + (SELECT coalesce(sum(length(CAST(name AS BLOB)) + length(CAST(config AS BLOB))), 0) FROM main.templates)
         + (SELECT coalesce(sum(length(CAST(name AS BLOB))), 0) FROM main.fields)
         + (SELECT coalesce(sum(length(CAST(name AS BLOB))), 0) FROM main.decks NOT INDEXED) > ?
         OR EXISTS(SELECT 1 FROM main.notetypes NOT INDEXED WHERE typeof(id) != 'integer' OR typeof(name) != 'text' OR typeof(config) != 'blob')
         OR EXISTS(SELECT 1 FROM main.templates WHERE typeof(ntid) != 'integer' OR typeof(ord) != 'integer' OR typeof(config) != 'blob')
         OR EXISTS(SELECT 1 FROM main.fields WHERE typeof(ntid) != 'integer' OR typeof(ord) != 'integer' OR typeof(name) != 'text')
         OR EXISTS(SELECT 1 FROM main.decks NOT INDEXED WHERE typeof(id) != 'integer' OR typeof(name) != 'text')",
    )
    .bind(ApkgLimits::MANIFEST as i64)
    .fetch_optional(&mut *conn)
    .await
    .map_err(invalid)?;
    if oversized.is_some() {
        return Err(CoreError::invalid("collection metadata has invalid types or exceeds 1 MiB"));
    }
    let mut models = BTreeMap::new();
    for row in sqlx::query("SELECT id, name, config FROM main.notetypes NOT INDEXED")
        .fetch_all(&mut *conn)
        .await
        .map_err(invalid)?
    {
        let config: Vec<u8> = row.try_get("config").map_err(invalid)?;
        let kind = NotetypeConfig::decode(config.as_slice()).map_err(invalid)?.kind;
        models.insert(
            row.try_get::<i64, _>("id").map_err(invalid)?.to_string(),
            Model {
                name: row.try_get("name").map_err(invalid)?,
                kind: u8::try_from(kind).map_err(invalid)?,
                flds: vec![],
                tmpls: vec![],
            },
        );
    }
    // Anki 导出的包里会留下已删除笔记类型的字段和模板，直接略过。
    for row in sqlx::query("SELECT ntid, ord, name FROM main.fields").fetch_all(&mut *conn).await.map_err(invalid)? {
        let Some(model) = models.get_mut(&row.try_get::<i64, _>("ntid").map_err(invalid)?.to_string()) else {
            continue;
        };
        model.flds.push(Field {
            name: row.try_get("name").map_err(invalid)?,
            ord: usize::try_from(row.try_get::<i64, _>("ord").map_err(invalid)?).map_err(invalid)?,
        });
    }
    for row in
        sqlx::query("SELECT ntid, ord, config FROM main.templates").fetch_all(&mut *conn).await.map_err(invalid)?
    {
        let Some(model) = models.get_mut(&row.try_get::<i64, _>("ntid").map_err(invalid)?.to_string()) else {
            continue;
        };
        let config: Vec<u8> = row.try_get("config").map_err(invalid)?;
        let config = TemplateConfig::decode(config.as_slice()).map_err(invalid)?;
        model.tmpls.push(Template {
            ord: u32::try_from(row.try_get::<i64, _>("ord").map_err(invalid)?).map_err(invalid)?,
            qfmt: config.qfmt,
            afmt: config.afmt,
        });
    }
    let mut decks = BTreeMap::new();
    for row in
        sqlx::query("SELECT id, name FROM main.decks NOT INDEXED").fetch_all(&mut *conn).await.map_err(invalid)?
    {
        // 新版用 0x1F 分隔上下级卡组，换回大家熟悉的写法。
        let name = row.try_get::<String, _>("name").map_err(invalid)?.replace('\x1f', "::");
        decks.insert(row.try_get::<i64, _>("id").map_err(invalid)?.to_string(), SourceDeck { name });
    }
    Ok((models, decks))
}
