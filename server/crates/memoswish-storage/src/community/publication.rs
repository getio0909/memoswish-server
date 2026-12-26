// 提案把有序修订和净化结果一起封存，批准只读取已存原件。
use super::*;
use crate::community::privacy::SnapshotPrivacy;
use memoswish_core::pronunciation::{face_recordings, public_reference, snapshot_recordings, tenant_reference};
use std::collections::{BTreeMap, HashSet};

mod forks {
    include!("forks.rs");
}
pub(super) use forks::report_source_ids;

#[derive(Default, Serialize, Deserialize)]
struct StoredDeckMetadata {
    primary: Option<CommunityDeckNotice>,
    versions: CommunityNotices,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_user_id: Option<String>,
}

// 仅服务端创建卡组时写入账户归属，旧通知和无通知的卡组均无可验证归属。
pub(super) fn deck_owner_sql() -> &'static str {
    if <Db as sqlx::Database>::NAME == "PostgreSQL" {
        "(CAST(d.community_notice AS JSONB)->>'owner_user_id')"
    } else {
        "(d.community_notice->>'owner_user_id')"
    }
}

mod overlap {
    include!("overlap.rs");
}

fn forbidden() -> CoreError {
    CoreError::Forbidden("source workspace owner or admin required".into())
}

fn hex_digest(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// APKG 转换器为原卡编号加上 anki: 前缀；短编号和便携包的裸位置没有足够区分度。
fn private_source_id(p: ContentProvenance) -> Option<String> {
    let id = p.source_id?;
    let digest = p.source_id_is_digest && id.strip_prefix("sha256:").is_some_and(|v| hex_digest(v, 64));
    let anki_id = id
        .strip_prefix("anki:")
        .is_some_and(|v| v.len() >= 13 && v.bytes().all(|b| b.is_ascii_digit()) && v.parse::<i64>().is_ok());
    (digest || anki_id).then_some(id)
}

fn record_asset(values: &mut HashSet<String>, asset: &AssetRef) {
    values.insert(asset.key.clone());
    // 旧数据中空主机或单个根分隔符只占位，没有指向具体资产。
    match url::Url::parse(&asset.url) {
        Ok(url) => {
            values.insert(asset.url.clone());
            values.insert(url.to_string());
        }
        Err(url::ParseError::RelativeUrlWithoutBase) if !asset.url.trim_matches('/').is_empty() => {
            values.insert(asset.url.clone());
        }
        _ => {}
    }
    if hex_digest(&asset.sha256, 64) {
        values.insert(asset.sha256.clone());
    }
}

async fn workspace_privacy(
    tx: &mut Tx<'_>,
    tenant: &str,
    user: &str,
    base: Option<&str>,
) -> CoreResult<SnapshotPrivacy> {
    let known: Vec<String> = sqlx::query_scalar(
        "SELECT user_id FROM membership_generations WHERE tenant_id=$1
         UNION ALL SELECT id FROM decks WHERE tenant_id=$1
         UNION ALL SELECT card_id FROM deleted_card_ids WHERE tenant_id=$1
         UNION ALL SELECT id FROM asset_records WHERE tenant_id=$1
         UNION ALL SELECT sha256 FROM asset_records WHERE tenant_id=$1
         UNION ALL SELECT object_key FROM asset_upload_attempts WHERE tenant_id=$1
         UNION ALL SELECT object_key FROM asset_read_metadata WHERE tenant_id=$1
         UNION ALL SELECT object_key FROM managed_object_writes WHERE tenant_id=$1
         UNION ALL SELECT id FROM bgm_tracks WHERE tenant_id=$1",
    )
    .bind(tenant)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let mut values: HashSet<_> = known.into_iter().collect();
    values.extend([tenant.to_owned(), user.to_owned()]);
    let tracks: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(body AS TEXT) FROM bgm_tracks WHERE tenant_id=$1
         UNION ALL SELECT track FROM bgm_publications WHERE tenant_id=$1
         UNION ALL SELECT result FROM bgm_publications WHERE tenant_id=$1 AND outcome='published'",
    )
    .bind(tenant)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for body in tracks {
        let track: BgmTrack = parse(&body)?;
        values.insert(track.id);
        record_asset(&mut values, &track.asset);
    }
    // 旧下载地址可只存在历史修订。按卡与修订分批读取，当前正文也覆盖旧库缺失的归档。
    let mut after = None::<String>;
    let mut revision = 0_i64;
    loop {
        let rows: Vec<(String, i64, Json<Card>)> = sqlx::query_as(
            "WITH bodies(id, rev, body) AS (
             SELECT id, CAST(0 AS BIGINT), body FROM cards WHERE tenant_id=$1
             UNION ALL SELECT card_id, revision, body FROM content_revisions WHERE tenant_id=$1)
             SELECT id,rev,body FROM bodies WHERE CAST($2 AS TEXT) IS NULL OR (id,rev)>($2,$3)
             ORDER BY id,rev LIMIT 32",
        )
        .bind(tenant)
        .bind(&after)
        .bind(revision)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
        let last = rows.len() < 32;
        for (id, rev, Json(card)) in rows {
            values.insert(id.clone());
            after = Some(id);
            revision = rev;
            if let Some(bgm) = &card.bgm {
                values.insert(bgm.track.id.clone());
            }
            for asset in memoswish_core::assets::card_assets(&card) {
                record_asset(&mut values, asset);
            }
            // 来源字段可存便携位置或普通标签，不能当作系统分配的卡片标识。
            values.extend(
                [
                    card.content.map(|m| m.provenance),
                    card.tts.and_then(|t| t.provenance),
                    card.bgm.and_then(|b| b.track.provenance),
                ]
                .into_iter()
                .flatten()
                .filter_map(private_source_id),
            );
        }
        if last {
            break;
        }
    }
    SnapshotPrivacy::new(values, base)
}

async fn validate(
    privacy: &SnapshotPrivacy,
    tx: &mut Tx<'_>,
    snapshot: &PublicDeckSnapshot,
    cards: &[CommunitySourceCard],
    notices: &[PublicAttribution],
) -> CoreResult<()> {
    use memoswish_core::content_validation::{MAX_BLOCKS_PER_FACE, validate_pronunciation_lang, validate_recording};

    for (source, card) in cards.iter().zip(&snapshot.cards) {
        for (name, blocks) in [("front", &card.front), ("back", &card.back)] {
            for (index, block) in blocks.iter().enumerate() {
                match block {
                    PublicBlock::Text { text, lang, title_lang, pronunciation_audio } => {
                        validate_pronunciation_lang(lang.as_deref())?;
                        validate_pronunciation_lang(title_lang.as_deref())?;
                        validate_recording(text, lang.as_deref().or(title_lang.as_deref()), pronunciation_audio.as_ref())?;
                        if title_lang.is_some() && (index != 0 || lang.is_some()) {
                            return Err(CoreError::invalid("title_lang must belong to the leading title"));
                        }
                    }
                    PublicBlock::Quote { text, lang, pronunciation_audio, .. } => {
                        validate_pronunciation_lang(lang.as_deref())?;
                        validate_recording(text, lang.as_deref(), pronunciation_audio.as_ref())?;
                    }
                    _ => {}
                }
            }
            let (_, _, remaining) = split_face(blocks);
            if remaining.len() > MAX_BLOCKS_PER_FACE {
                return Err(CoreError::invalid(format!(
                    "card {}: projected {name} exceeds {MAX_BLOCKS_PER_FACE} content blocks",
                    source.card_id
                )));
            }
        }
    }
    if snapshot.title.trim().chars().count() > memoswish_core::content_validation::MAX_TITLE_CHARS
        || snapshot.language.len() > 64
    {
        return Err(CoreError::invalid("invalid portable deck metadata"));
    }
    let mut seen = HashSet::new();
    let mut bytes = 0;
    for asset in snapshot_recordings(snapshot) {
        if *asset != public_reference(asset)? {
            return Err(CoreError::invalid("invalid public pronunciation reference"));
        }
        if seen.insert(&asset.key) {
            bytes += asset.bytes;
        }
    }
    if bytes > 8 * 1024 * 1024 {
        return Err(CoreError::invalid("public pronunciation recordings exceed 8 MiB"));
    }
    // 独立检查类型化媒体槽位，只将允许公开的文字与来源交给隐私扫描。
    let mut scrubbed = snapshot.clone();
    for block in scrubbed.cards.iter_mut().flat_map(|card| card.front.iter_mut().chain(&mut card.back)) {
        match block {
            PublicBlock::Text { pronunciation_audio, .. } | PublicBlock::Quote { pronunciation_audio, .. } => {
                *pronunciation_audio = None;
            }
            _ => {}
        }
    }
    let mut value = serde_json::to_value(&scrubbed).map_err(CoreError::internal)?;
    if privacy.private_value(&value["attribution"]) {
        return Err(CoreError::invalid(PRIVATE_ATTRIBUTION_MESSAGE));
    }
    // 该字段只能由协议枚举序列化；即使私有旧标识的拼写与它归一化后相同，也允许选择公开预设。
    if let Some(fields) = value.as_object_mut() {
        fields.remove("bgm_preset_id");
    }
    if privacy.private_value(&value) {
        return Err(CoreError::invalid("public snapshot contains private information"));
    }
    let payload = json(snapshot)?;
    if payload.len() > 128 * 1024 {
        return Err(CoreError::invalid("oversized public snapshot"));
    }
    let attr = attribution_for_catalog(&snapshot.attribution, notices);
    let attribution = json(&attr)?;
    value["attribution"] = serde_json::to_value(attr).map_err(CoreError::internal)?;
    let payload = json(&value)?;
    let ids: Vec<_> = attribution_uuids(&payload).collect::<HashSet<_>>().into_iter().collect();
    for chunk in ids.chunks(256) {
        let mut query = sqlx::QueryBuilder::<Db>::new("WITH candidates(id) AS (");
        query.push_values(chunk, |mut row, id| {
            row.push_bind(*id);
        });
        query.push(
            ") SELECT x.id FROM candidates x
                         WHERE NOT EXISTS (SELECT 1 FROM community_authors a WHERE a.public_author_id=LOWER(x.id))
                           AND NOT EXISTS (SELECT 1 FROM community_catalog c WHERE c.public_deck_id=LOWER(x.id))",
        );
        let unknown = query.build_query_scalar::<String>().fetch_all(&mut **tx).await.map_err(db)?;
        if !unknown.is_empty() {
            let message = if unknown.iter().any(|id| attribution.contains(id)) {
                PRIVATE_ATTRIBUTION_MESSAGE
            } else {
                "public snapshot contains private information"
            };
            return Err(CoreError::invalid(message));
        }
    }
    Ok(())
}

fn sanitize_face(
    face: &CardFace,
    privacy: &SnapshotPrivacy,
    omitted: &mut Vec<String>,
) -> CoreResult<Vec<PublicBlock>> {
    let mut out = Vec::new();
    for (text, title_lang, asset) in std::iter::once((
        &face.title, face.title_lang.clone(), face.title_pronunciation_audio.as_ref().and_then(Option::as_ref),
    )).chain(face.subtitle.iter().map(|text| (text, None, None)))
    {
        if privacy.private_text(text) {
            omitted.push("private reference".into())
        } else if !text.trim().is_empty() {
            out.push(PublicBlock::Text { text: text.clone(), lang: None, title_lang, pronunciation_audio: asset.map(public_reference).transpose()? })
        }
    }
    for b in &face.blocks {
        let mut block = match b {
            ContentBlock::Text { text, lang, .. } if !text.trim().is_empty() => PublicBlock::Text { text: text.clone(), lang: lang.clone(), title_lang: None, pronunciation_audio: None },
            ContentBlock::Code { language, source, highlight_lines } if !source.trim().is_empty() => {
                PublicBlock::Code {
                    language: language.clone(),
                    source: source.clone(),
                    highlight_lines: highlight_lines.clone(),
                }
            }
            ContentBlock::Math { latex, display } if !latex.trim().is_empty() => {
                PublicBlock::Math { latex: latex.clone(), display: *display }
            }
            ContentBlock::Quote { text, source, lang, .. } if !text.trim().is_empty() => {
                PublicBlock::Quote { text: text.clone(), source: source.clone(), lang: lang.clone(), pronunciation_audio: None }
            }
            ContentBlock::List { items, ordered } if items.iter().any(|v| !v.trim().is_empty()) => {
                PublicBlock::List { items: items.clone(), ordered: *ordered }
            }
            ContentBlock::Table { header, rows }
                if header.iter().chain(rows.iter().flatten()).any(|v| !v.trim().is_empty()) =>
            {
                PublicBlock::Table { header: header.clone(), rows: rows.clone() }
            }
            ContentBlock::Image { .. } => {
                omitted.push("image".into());
                continue;
            }
            ContentBlock::Link { .. } => {
                omitted.push("link".into());
                continue;
            }
            _ => continue,
        };
        if privacy.private_value(&serde_json::to_value(&block).map_err(CoreError::internal)?) {
            omitted.push("private reference".into())
        } else {
            match &mut block {
                PublicBlock::Text { pronunciation_audio, .. } | PublicBlock::Quote { pronunciation_audio, .. } => {
                    *pronunciation_audio = b.pronunciation_audio().map(public_reference).transpose()?;
                }
                _ => {}
            }
            out.push(block)
        }
    }
    Ok(out)
}

fn origin_uuid(id: &str) -> bool {
    attribution_uuids(id).any(|candidate| candidate == id)
}

fn version_reference(source: &str) -> bool {
    source.rsplit_once(" v").is_some_and(|(id, version)| {
        origin_uuid(id) && version.parse::<u32>().is_ok_and(|v| v > 0 && v.to_string() == version)
    })
}

// 外站引用作为来源的一项保存，再次复制时仍可辨认原作者和作品。
fn external_author(source: &str) -> Option<&str> {
    let (work, author) = source.strip_prefix("External origin: ")?.strip_suffix(')')?.rsplit_once(" (")?;
    (version_reference(work) && origin_uuid(author)).then_some(author)
}

// 本地目录检查只处理署名的副本；完整公开原文仍须通过隐私扫描，且参与提案摘要。
fn attribution_for_catalog(attribution: &PublicAttribution, notices: &[PublicAttribution]) -> PublicAttribution {
    let mut attr = attribution.clone();
    for notice in notices.iter().rev() {
        let mut checked = notice.credits.clone();
        let foreign = notice.sources.iter().any(|s| external_author(s).is_some());
        let legacy_history = foreign && notice.sources.iter().skip(1).any(|s| version_reference(s));
        for source in &notice.sources {
            if let Some(author) = external_author(source) {
                checked = checked.replace(&format!(" ({author}) · "), " · ");
                attr.sources.retain(|s| s != source);
            } else if legacy_history && version_reference(source) {
                attr.sources.retain(|s| s != source);
            }
        }
        // 作品在来源实例内改编时，旧版只在来源写作品和版本，并在独立署名行写作者。
        if legacy_history {
            checked = checked
                .lines()
                .map(|line| {
                    if let Some((credit, rest)) = line.split_once(") · ")
                        && let Some((name, id)) = credit.rsplit_once(" (")
                        && !name.is_empty()
                        && name.chars().count() <= 80
                        && origin_uuid(id)
                    {
                        return format!("{name} · {rest}");
                    }
                    line.to_owned()
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        if let Some(start) = attr.credits.rfind(&notice.credits) {
            attr.credits.replace_range(start..start + notice.credits.len(), &checked);
        }
    }
    attr
}

async fn inherited_notice(
    tx: &mut Tx<'_>,
    tenant: &str,
    deck: &str,
    (id, version): (String, u32),
    mut previous: PublicAttribution,
) -> CoreResult<PublicAttribution> {
    // 目录中的作品按原版核对，包括已撤展的版本。外站作品只保留署名，不建立本站身份绑定。
    let (raw, local): (Option<String>, bool) = sqlx::query_as(
        "SELECT (SELECT snapshot_json FROM community_versions WHERE public_deck_id=LOWER($1) AND public_version=$2),
                EXISTS(SELECT 1 FROM community_catalog WHERE public_deck_id=LOWER($1))
                OR EXISTS(SELECT 1 FROM community_forks WHERE tenant_id=$3 AND deck_id=$4 AND public_deck_id=LOWER($1))",
    )
    .bind(&id)
    .bind(i64::from(version))
    .bind(tenant)
    .bind(deck)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let source = if local {
        let original: PublicDeckSnapshot =
            parse(&raw.ok_or_else(|| CoreError::invalid("invalid community origin version"))?)?;
        // 分享地址来自复制时的实例配置，不属于发布者确认的快照。
        previous.source_url = None;
        if previous != original.attribution {
            return Err(CoreError::invalid("community origin attribution does not match the published version"));
        }
        format!("{id} v{version}")
    } else {
        let starter = matches!(id.as_str(), "starter-paper-folds" | "starter-grid-walk")
            && previous.author.public_author_id == "starter-press"
            && version == 1;
        if !(starter || origin_uuid(&id) && origin_uuid(&previous.author.public_author_id)) {
            return Err(CoreError::invalid("invalid external community origin"));
        }
        format!("External origin: {id} v{version} ({})", previous.author.public_author_id)
    };
    previous.credits =
        format!("{} ({}) · {}", previous.author.pseudonym, previous.author.public_author_id, previous.credits);
    previous.sources.insert(0, source);
    previous.rights_statement = format!("CC-BY-SA-4.0 · {}", previous.rights_statement);
    Ok(previous)
}

pub(super) enum Access {
    Publication,
    AgentProposal,
    OwnerReports,
    Fork,
    ForkUpdate,
    Profile,
}
impl Repo {
    pub(super) async fn community_workspace(&self, tenant: &str, p: &Principal, access: Access) -> CoreResult<Tx<'_>> {
        if matches!(access, Access::AgentProposal)
            || matches!(access, Access::OwnerReports) && p.via == "mcp_oauth"
        {
            p.require(Permission::CommunityPublish)?;
        } else if p.via != "session" || p.scopes.is_some() {
            return Err(CoreError::Forbidden("first-party workspace session required".into()));
        }
        let mut tx = self.lifecycle_tx(&[tenant.to_owned()]).await?;
        let required: &[Permission] = match access {
            Access::Publication | Access::Fork | Access::ForkUpdate => &[Permission::ContentWrite],
            Access::AgentProposal => &[Permission::CommunityPublish],
            Access::OwnerReports => &[Permission::ContentRead],
            Access::Profile => &[],
        };
        let current = Self::author_authorize(&mut tx, tenant, p, required).await?;
        // 私有卡组归工作区所有，只有当前工作区所有者可原地升级。
        if matches!(access, Access::ForkUpdate) && current.role != Role::Owner {
            return Err(CoreError::Forbidden("fork updates require the workspace owner".into()));
        }
        let publish = matches!(access, Access::Publication | Access::AgentProposal);
        if (publish || matches!(access, Access::OwnerReports)) && !matches!(current.role, Role::Owner | Role::Admin) {
            return Err(forbidden());
        }
        let banned: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM community_bans WHERE user_id=$1 AND (kind='account' OR $2)")
                .bind(&p.user_id)
                .bind(publish)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if banned != 0 {
            return Err(CoreError::Forbidden("community access suspended".into()));
        }
        Ok(tx)
    }

    pub(super) async fn visible_fork_source(
        tx: &mut Tx<'_>, p: &Principal, id: &str, version: u32,
    ) -> CoreResult<PublicDeckDetail> {
        Self::visible_detail(tx, CatalogViewer::Account { user_id: &p.user_id }, id, Some(version))
            .await?
            .ok_or_else(missing)
    }

    pub(crate) async fn forget_community_fork(tx: &mut Tx<'_>, tenant: &str, deck: &str) -> CoreResult<()> {
        sqlx::query("DELETE FROM community_forks WHERE tenant_id=$1 AND deck_id=$2")
            .bind(tenant)
            .bind(deck)
            .execute(&mut **tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn fork_origin(tx: &mut Tx<'_>, tenant: &str, deck: &str) -> CoreResult<Option<(String, i64, String)>> {
        sqlx::query_as(
            "SELECT public_deck_id,public_version,attribution_json
             FROM community_forks
             WHERE tenant_id=$1 AND deck_id=$2
             UNION ALL
             SELECT public_deck_id,public_version,attribution_json FROM community_fork_updates
             WHERE tenant_id=$1 AND deck_id=$2
             ORDER BY public_version DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(deck)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)
    }

    pub(crate) async fn deck_notices_tx(
        tx: &mut Tx<'_>,
        tenant: &str,
        deck: &str,
    ) -> CoreResult<(Option<CommunityDeckNotice>, CommunityNotices)> {
        let (primary, versions) = Self::stored_deck_notices_tx(tx, tenant, deck).await?;
        if let Some((id, version, raw)) = Self::fork_origin(tx, tenant, deck).await? {
            return Ok((Some(CommunityDeckNotice {
                origin: CommunityFork {
                    public_deck_id: id,
                    public_version: version.try_into().map_err(CoreError::internal)?,
                },
                attribution: parse(&raw)?,
            }), versions));
        }
        Ok((primary, versions))
    }

    pub(crate) async fn stored_deck_notices_tx(
        tx: &mut Tx<'_>, tenant: &str, deck: &str,
    ) -> CoreResult<(Option<CommunityDeckNotice>, CommunityNotices)> {
        let notices = Self::stored_deck_metadata_tx(tx, tenant, deck).await?;
        Ok((notices.primary, notices.versions))
    }

    async fn stored_deck_metadata_tx(tx: &mut Tx<'_>, tenant: &str, deck: &str) -> CoreResult<StoredDeckMetadata> {
        let raw: Option<String> = sqlx::query_scalar("SELECT community_notice FROM decks WHERE tenant_id=$1 AND id=$2")
            .bind(tenant)
            .bind(deck)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .flatten();
        let Some(raw) = raw else { return Ok(StoredDeckMetadata::default()) };
        if let Ok(notice) = serde_json::from_str::<CommunityDeckNotice>(&raw) {
            return Ok(StoredDeckMetadata { primary: Some(notice), ..Default::default() });
        }
        parse(&raw)
    }

    pub(crate) fn encode_owned_deck_metadata(
        primary: Option<CommunityDeckNotice>, versions: CommunityNotices, owner_user_id: &str,
    ) -> CoreResult<String> {
        json(&StoredDeckMetadata { primary, versions, owner_user_id: Some(owner_user_id.into()) })
    }

    async fn inherited_attributions(
        tx: &mut Tx<'_>,
        tenant: &str,
        deck: &str,
        cards: &[Card],
    ) -> CoreResult<BTreeMap<(String, u32), PublicAttribution>> {
        let mut origins = BTreeMap::new();
        let (primary, imported) = Self::deck_notices_tx(tx, tenant, deck).await?;
        if let Some(notice) = primary {
            if notice.origin.public_deck_id.trim().is_empty() || notice.origin.public_version == 0 {
                return Err(CoreError::invalid("invalid inherited community attribution"));
            }
            origins.insert((notice.origin.public_deck_id, notice.origin.public_version), notice.attribution);
        }
        let mut fork_attributions: BTreeMap<_, _> = Self::fork_notices_tx(tx, tenant, deck).await?
            .into_iter().map(|notice| ((notice.origin.public_deck_id, notice.origin.public_version), notice.attribution)).collect();
        let invalid = || CoreError::invalid("invalid inherited community attribution");
        for card in cards {
            let origin = card.attributes.get("community_origin");
            let attribution = card.attributes.get("community_attribution");
            if origin.is_none() && attribution.is_none() {
                continue;
            }
            let origin: CommunityFork =
                serde_json::from_value(origin.ok_or_else(invalid)?.clone()).map_err(|_| invalid())?;
            if origin.public_deck_id.trim().is_empty() || origin.public_version == 0 {
                return Err(invalid());
            }
            let key = (origin.public_deck_id, origin.public_version);
            let value = attribution.ok_or_else(invalid)?;
            if let Some(digest) = value.as_str() {
                // 长署名只存一份。即使只选择引用卡，也能从同一卡组取回且核对原文。
                if let Some(stored) = fork_attributions.remove(&key) {
                    origins.entry(key.clone()).or_insert(stored);
                }
                if let Some(notice) = imported.get(digest)
                    && notice.origins.iter().any(|origin| origin.public_deck_id == key.0 && origin.public_version == key.1)
                {
                    origins.entry(key.clone()).or_insert_with(|| notice.attribution.clone());
                }
                if !origins.contains_key(&key) {
                    let raw: String = sqlx::query_scalar(
                        "SELECT CAST(body->'attributes'->'community_attribution' AS TEXT) FROM cards
                         WHERE tenant_id=$1 AND deck_id=$2
                           AND body->'attributes'->'community_origin'->>'public_deck_id'=$3
                           AND CAST(body->'attributes'->'community_origin'->>'public_version' AS TEXT)=$4
                           AND body->'attributes'->'community_attribution'->'author' IS NOT NULL
                         ORDER BY id LIMIT 1",
                    )
                    .bind(tenant)
                    .bind(deck)
                    .bind(&key.0)
                    .bind(key.1.to_string())
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(db)?
                    .ok_or_else(invalid)?;
                    origins.insert(key.clone(), serde_json::from_str(&raw).map_err(|_| invalid())?);
                }
                if sha256_hex(json(&origins[&key])?.as_bytes()) != digest {
                    return Err(invalid());
                }
                continue;
            }
            let inherited: PublicAttribution = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
            if origins.entry(key).or_insert_with(|| inherited.clone()) != &inherited {
                return Err(invalid());
            }
        }
        Ok(origins)
    }

    async fn source_cards(
        tx: &mut Tx<'_>,
        tenant: &str,
        deck: &str,
        revision: u32,
        cards: &[CommunitySourceCard],
    ) -> CoreResult<Vec<Card>> {
        let actual: Option<i64> = sqlx::query_scalar("SELECT revision FROM decks WHERE tenant_id=$1 AND id=$2")
            .bind(tenant)
            .bind(deck)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
        if actual != Some(revision.into()) {
            return Err(changed());
        }
        let mut selected = Vec::new();
        let mut drafts = Vec::new();
        for r in cards {
            let c = Self::author_current(tx, tenant, &r.card_id).await?.ok_or_else(missing)?;
            if c.deck_id != deck || c.revision != r.revision {
                return Err(changed());
            }
            if !memoswish_core::content_lifecycle::published(&c) {
                drafts.push(c.id.clone());
            }
            selected.push(c)
        }
        if !drafts.is_empty() {
            return Err(CoreError::CommunityDrafts(drafts));
        }
        Ok(selected)
    }
    async fn check_target(tx: &mut Tx<'_>, p: &Principal, c: &CanonicalCommunityProposal) -> CoreResult<()> {
        if let PublicationTarget::Update { public_deck_id, expected_version } = &c.target {
            let owned: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
             FROM community_source_decks s
             JOIN community_catalog c ON c.public_deck_id=s.public_deck_id
             WHERE s.tenant_id=$1
             AND s.source_deck_id=$2
             AND c.public_deck_id=$3
             AND c.public_author_id=$4
             AND c.current_version=$5",
            )
            .bind(&p.tenant_id)
            .bind(&c.source_deck_id)
            .bind(public_deck_id)
            .bind(&c.snapshot.attribution.author.public_author_id)
            .bind(i64::from(*expected_version))
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
            if owned != 1
                || Self::visible_detail(tx, CatalogViewer::Account { user_id: &p.user_id }, public_deck_id, None)
                    .await?
                    .is_none()
            {
                return Err(changed());
            }
        }
        Ok(())
    }
}
type Stored = (String, String, String, i64);
fn preview(id: &str, (canonical, digest, omitted, expires): Stored) -> CoreResult<CommunityProposalPreview> {
    let c: CanonicalCommunityProposal = parse(&canonical)?;
    Ok(CommunityProposalPreview {
        receipt: CommunityProposalReceipt {
            proposal_id: id.into(),
            snapshot_digest: digest.try_into().map_err(CoreError::internal)?,
            confirmation_url: format!("community/confirm/{id}"),
            expires_at: chrono::DateTime::from_timestamp_millis(expires)
                .ok_or_else(|| CoreError::internal("invalid proposal deadline"))?,
        },
        target: c.target.into(),
        snapshot: c.snapshot,
        omitted_items: parse(&omitted)?,
        client_label: c.client_id,
    })
}
#[async_trait]
impl CommunityPublicationRepo for Repo {
    async fn deck_notices(&self, tenant: &str, deck: &str) -> CoreResult<(Option<CommunityDeckNotice>, Vec<CommunityDeckNotice>, CommunityNotices)> {
        let mut tx = self.pool().begin().await.map_err(db)?;
        let (primary, imported) = Self::deck_notices_tx(&mut tx, tenant, deck).await?;
        Ok((primary, Self::fork_notices_tx(&mut tx, tenant, deck).await?, imported))
    }

    async fn propose(
        &self,
        tenant: &str,
        p: &Principal,
        q: &CommunityProposalRequest,
        base: Option<&str>,
        agent_proposal_limit: u32,
    ) -> CoreResult<CommunityProposalPreview> {
        let delegated = p.via == "mcp_oauth";
        let access = if delegated { Access::AgentProposal } else { Access::Publication };
        let mut tx = self.community_workspace(tenant, p, access).await?;
        let binding = if delegated {
            let binding = Self::proposal_binding(&mut tx, tenant, p).await?;
            Self::check_proposal_budget(&mut tx, &p.user_id, agent_proposal_limit).await?;
            Some(binding)
        } else {
            None
        };
        let mut unique = HashSet::new();
        if q.cards.is_empty()
            || q.cards.len() > 100
            || q.cards.iter().any(|r| !unique.insert(&r.card_id))
            || [&q.title, &q.language, &q.credits, &q.rights_statement].iter().any(|s| s.trim().is_empty())
            || q.sources.is_empty()
            || q.sources.iter().any(|s| s.trim().is_empty())
        {
            return Err(CoreError::invalid("unique cards, public metadata and rights declarations required"));
        }
        let cards = Self::source_cards(&mut tx, tenant, &q.source_deck_id, q.source_deck_revision, &q.cards).await?;
        let author = if delegated {
            Self::proposal_author(&mut tx, tenant, p, &q.pseudonym).await?
        } else {
            Self::remember_author(&mut tx, tenant, p, &q.pseudonym).await?
        };
        let mut snapshot = PublicDeckSnapshot {
            title: q.title.clone(),
            description: q.description.clone(),
            language: q.language.clone(),
            tags: q.tags.clone(),
            difficulty: q.difficulty.clone(),
            bgm_preset_id: q.bgm_preset_id.clone(),
            cards: vec![],
            attribution: PublicAttribution {
                author,
                license: CommunityLicense::CcBySa40,
                credits: q.credits.clone(),
                sources: q.sources.clone(),
                rights_statement: q.rights_statement.clone(),
                modification_note: q.modification_note.clone(),
                source_url: None,
            },
        };
        let mut omitted = Vec::new();
        let origins = Self::inherited_attributions(&mut tx, tenant, &q.source_deck_id, &cards).await?;
        let privacy = workspace_privacy(&mut tx, tenant, &p.user_id, base).await?;
        let mut credits = HashSet::from([q.credits.clone()]);
        let mut rights = HashSet::from([q.rights_statement.clone()]);
        for previous in origins.values() {
            credits.extend([previous.credits.clone(), previous.author.pseudonym.clone()]);
            rights.extend(["CC-BY-SA-4.0".into(), format!("CC-BY-SA-4.0\n{}", previous.rights_statement)]);
        }
        for (selected, card) in q.cards.iter().zip(&cards) {
            if card.tts.is_some() || card.bgm.is_some() || card.visual.image.is_some() || !card.attributes.is_empty() {
                omitted.push("private media or attributes".into())
            }
            let front = sanitize_face(&card.front, &privacy, &mut omitted)?;
            let mut back = sanitize_face(&card.back, &privacy, &mut omitted)?;
            if selected.public_tags.len() > 16
                || selected.public_tags.iter().any(|tag| {
                    tag.is_empty()
                        || tag.chars().count() > 80
                        || tag.chars().any(char::is_control)
                        || !card.tags.contains(tag)
                        || privacy.private_text(tag)
                })
            {
                return Err(CoreError::invalid("invalid public card tags"));
            }
            // 所选标签进入背面纯文本，同时出现在既有审批预览中。
            back.extend(selected.public_tags.iter().map(|tag| PublicBlock::Text { text: tag.clone(), lang: None, title_lang: None, pronunciation_audio: None }));
            if front.is_empty() && back.is_empty() {
                return Err(CoreError::invalid("empty public card"));
            }
            snapshot.cards.push(PublicCardSnapshot { front, back });
            if let Some(meta) = &card.content {
                let src = &meta.provenance;
                if !matches!(src.method.as_str(), "" | "manual" | "starter") && src.rights.trim().is_empty() {
                    return Err(CoreError::invalid("source rights required"));
                }
                for text in &src.sources {
                    if !snapshot.attribution.sources.contains(text) {
                        snapshot.attribution.sources.push(text.clone())
                    }
                }
                for (dest, extra, seen) in [
                    (&mut snapshot.attribution.credits, &src.attribution, &mut credits),
                    (&mut snapshot.attribution.rights_statement, &src.rights, &mut rights),
                ] {
                    if !extra.is_empty() && seen.insert(extra.clone()) {
                        dest.push('\n');
                        dest.push_str(extra)
                    }
                }
            }
        }
        // 按作品和版本合并复制记录及便携包的署名，每个来源只追加一次。
        let mut notices = Vec::new();
        for (origin, previous) in origins {
            let previous = inherited_notice(&mut tx, tenant, &q.source_deck_id, origin, previous).await?;
            let attr = &mut snapshot.attribution;
            attr.credits = format!("{}\n{}", attr.credits, previous.credits);
            for source in &previous.sources {
                if !attr.sources.contains(source) {
                    attr.sources.push(source.clone());
                }
            }
            attr.rights_statement = format!("{}\n{}", attr.rights_statement, previous.rights_statement);
            attr.modification_note = format!("{}\n{}", previous.modification_note, attr.modification_note);
            notices.push(previous);
        }
        validate(&privacy, &mut tx, &snapshot, &q.cards, &notices).await?;
        let (client_id, grant_id) = binding.unzip();
        let c = CanonicalCommunityProposal {
            tenant_id: tenant.into(),
            user_id: p.user_id.clone(),
            client_id: client_id.clone(),
            grant_id: grant_id.clone(),
            target: q.target.clone(),
            source_deck_id: q.source_deck_id.clone(),
            source_deck_revision: q.source_deck_revision,
            cards: q.cards.clone(),
            snapshot,
        };
        Self::check_target(&mut tx, p, &c).await?;
        // 定型载荷没有浮点数、动态属性名或超出安全整数范围的数字。
        let mut value = serde_json::to_value(c).map_err(CoreError::internal)?;
        value.sort_all_objects();
        let canonical = json(&value)?;
        let digest = sha256_hex(canonical.as_bytes());
        let id = new_id();
        let now = Self::asset_now(&mut tx).await?;
        sqlx::query(
            "DELETE
             FROM community_proposals
             WHERE tenant_id=$1
             AND user_id=$2
             AND status!='approved'
             AND expires_at_ms<=$3",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM community_proposals WHERE tenant_id=$1 AND user_id=$2 AND status='pending'",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if pending >= 50 {
            return Err(CoreError::QuotaExceeded("pending community proposal limit reached".into()));
        }
        let expires = now + 900_000;
        if delegated {
            sqlx::query("INSERT INTO community_proposal_usage(user_id, expires_at_ms) VALUES($1,$2)")
                .bind(&p.user_id)
                .bind(expires)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        let omitted = json(&omitted)?;
        sqlx::query("INSERT INTO community_proposals(proposal_id,tenant_id,user_id,canonical_json,snapshot_digest,omitted_items_json,expires_at_ms,status,client_id,grant_id)
             VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,$9)")
 .bind(&id)
            .bind(tenant)
            .bind(&p.user_id)
            .bind(&canonical)
            .bind(&digest)
            .bind(&omitted)
            .bind(expires)
            .bind(client_id)
            .bind(grant_id)
            .execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        preview(&id, (canonical, digest, omitted, expires))
    }
    async fn publication_status(
        &self,
        tenant: &str,
        p: &Principal,
        id: &str,
    ) -> CoreResult<CommunityPublicationStatus> {
        let mut tx = self.community_workspace(tenant, p, Access::AgentProposal).await?;
        let (client, grant) = Self::proposal_binding(&mut tx, tenant, p).await?;
        let now = Self::asset_now(&mut tx).await?;
        let (status, receipt): (String, Option<String>) = sqlx::query_as(
            "SELECT CASE WHEN status='pending' AND expires_at_ms<=$6 THEN 'expired' ELSE status END,receipt_json
             FROM community_proposals WHERE tenant_id=$1 AND user_id=$2 AND client_id=$3 AND grant_id=$4 AND proposal_id=$5"
        ).bind(tenant).bind(&p.user_id).bind(client).bind(grant).bind(id).bind(now)
            .fetch_optional(&mut *tx).await.map_err(db)?.ok_or_else(missing)?;
        let publication = receipt
            .as_deref()
            .map(parse::<PublicDeckDetail>)
            .transpose()?
            .map(|d| CommunityFork { public_deck_id: d.public_deck_id, public_version: d.public_version });
        Ok(CommunityPublicationStatus { status, publication })
    }
    async fn pending(&self, tenant: &str, p: &Principal) -> CoreResult<Vec<CommunityProposalPreview>> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let now = Self::asset_now(&mut tx).await?;
        let rows = sqlx::query(
            "SELECT proposal_id,canonical_json,snapshot_digest,omitted_items_json,expires_at_ms
             FROM community_proposals
             WHERE tenant_id=$1
             AND user_id=$2
             AND status='pending'
             AND expires_at_ms>$3
             ORDER BY proposal_id",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        rows.iter().map(|r| preview(r.get(0), (r.get(1), r.get(2), r.get(3), r.get(4)))).collect()
    }
    async fn published(&self, tenant: &str, p: &Principal) -> CoreResult<Vec<PublishedDeck>> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let rows: Vec<(String, String, i64, i64, String, i64)> = sqlx::query_as(
            "SELECT s.source_deck_id,c.public_deck_id,c.current_version,c.added_by_count,v.snapshot_json,v.published_at_ms
             FROM community_source_decks s
             JOIN community_catalog c ON c.public_deck_id=s.public_deck_id
             JOIN community_versions v ON v.public_deck_id=c.public_deck_id AND v.public_version=c.current_version
             JOIN community_authors a ON a.public_author_id=c.public_author_id
             JOIN community_author_bindings b ON b.public_author_id=c.public_author_id
             WHERE s.tenant_id=$1 AND b.tenant_id=$1 AND b.user_id=$2
             AND c.visibility='published' AND c.taken_down=0 AND v.taken_down=0 AND a.banned=0
             ORDER BY v.published_at_ms DESC,c.public_deck_id",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|(source_deck_id, public_deck_id, version, added, snapshot, published)| {
                let snapshot: PublicDeckSnapshot = parse(&snapshot)?;
                Ok(PublishedDeck {
                    source_deck_id,
                    public_deck_id,
                    public_version: version.try_into().map_err(CoreError::internal)?,
                    title: snapshot.title,
                    card_count: snapshot.cards.len().try_into().map_err(CoreError::internal)?,
                    added_by_count: added.try_into().map_err(CoreError::internal)?,
                    published_at: chrono::DateTime::from_timestamp_millis(published)
                        .ok_or_else(|| CoreError::internal("invalid publication time"))?,
                })
            })
            .collect()
    }
    async fn proposal(&self, a: &AccountPrincipal, id: &str) -> CoreResult<Option<CommunityProposalPreview>> {
        let mut tx = self.community_account(a).await?;
        let now = Self::asset_now(&mut tx).await?;
        let hash = a.session_access_hash.as_deref().ok_or_else(|| CoreError::Unauthorized("missing session".into()))?;
        let selected = Self::session_access_tx(&mut tx, hash).await?.credential.tenant_id;
        let row = sqlx::query_as::<_, Stored>(
            "SELECT p.canonical_json,p.snapshot_digest,p.omitted_items_json,p.expires_at_ms
             FROM community_proposals p JOIN tenant_memberships m ON m.user_id=p.user_id AND m.tenant_id=p.tenant_id
             WHERE p.user_id=$1 AND p.proposal_id=$2 AND m.role IN ('owner','admin')
             AND p.status='pending' AND p.expires_at_ms>$3 AND (CAST($4 AS TEXT) IS NULL OR p.tenant_id=$4)",
        )
        .bind(&a.user_id)
        .bind(id)
        .bind(now)
        .bind(selected)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        row.map(|r| preview(id, r)).transpose()
    }
    async fn approval_recording_sources(
        &self, tenant: &str, p: &Principal, q: &CommunityApproval,
    ) -> CoreResult<Vec<(String, AssetRef)>> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let row: Option<(String, String, i64, String)> = sqlx::query_as(
            "SELECT canonical_json,snapshot_digest,expires_at_ms,status FROM community_proposals
             WHERE tenant_id=$1 AND user_id=$2 AND proposal_id=$3",
        )
        .bind(tenant).bind(&p.user_id).bind(&q.proposal_id)
        .fetch_optional(&mut *tx).await.map_err(db)?;
        let (raw, digest, expires, status) = row.ok_or_else(missing)?;
        if digest != q.snapshot_digest.as_str() || sha256_hex(raw.as_bytes()) != digest {
            return Err(changed());
        }
        if status == "approved" {
            return Ok(vec![]);
        }
        let c: CanonicalCommunityProposal = parse(&raw)?;
        if status != "pending" || Self::asset_now(&mut tx).await? >= expires || q.license != c.snapshot.attribution.license {
            return Err(changed());
        }
        let mut expected: BTreeMap<_, _> = snapshot_recordings(&c.snapshot).map(|a| (&a.key, a)).collect();
        if expected.is_empty() {
            return Ok(vec![]);
        }
        if let (Some(client), Some(grant)) = (&c.client_id, &c.grant_id) {
            Self::check_proposal_grant(&mut tx, tenant, p, client, grant).await?;
        }
        Self::check_target(&mut tx, p, &c).await?;
        let cards = Self::source_cards(&mut tx, tenant, &c.source_deck_id, c.source_deck_revision, &c.cards).await?;
        let mut sources = vec![];
        for card in cards {
            for asset in [&card.front, &card.back].into_iter().flat_map(face_recordings) {
                let public = public_reference(asset)?;
                if expected.get(&public.key).is_some_and(|a| **a == public) {
                    expected.remove(&public.key);
                    sources.push((card.id.clone(), asset.clone()));
                }
            }
        }
        if !expected.is_empty() {
            return Err(changed());
        }
        Ok(sources)
    }

    async fn catalog_recording(
        &self, viewer: CatalogViewer<'_>, id: &str, version: u32, clip: &str,
    ) -> CoreResult<Option<AssetRef>> {
        let mut tx = self.pool().begin().await.map_err(db)?;
        let Some(detail) = Self::visible_detail(&mut tx, viewer, id, Some(version)).await? else { return Ok(None); };
        let Some(asset) = snapshot_recordings(&detail.snapshot).find(|a| a.key == clip) else { return Ok(None); };
        let tenant: Option<String> = sqlx::query_scalar("SELECT tenant_id FROM community_source_decks WHERE public_deck_id=$1")
            .bind(id).fetch_optional(&mut *tx).await.map_err(db)?;
        tenant.map(|tenant| tenant_reference(&tenant, asset)).transpose()
    }

    async fn approve_with_recordings(
        &self,
        tenant: &str,
        p: &Principal,
        q: &CommunityApproval,
        base: Option<&str>,
        recordings_ready: bool,
    ) -> CoreResult<PublicDeckDetail> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let r = sqlx::query(
            "SELECT canonical_json,snapshot_digest,status,receipt_json,expires_at_ms,client_id,grant_id
             FROM community_proposals
             WHERE tenant_id=$1
             AND user_id=$2
             AND proposal_id=$3",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(&q.proposal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(missing)?;
        let raw: &str = r.get(0);
        let c: CanonicalCommunityProposal = parse(raw)?;
        if q.snapshot_digest.as_str() != r.get::<&str, _>(1)
            || sha256_hex(raw.as_bytes()) != q.snapshot_digest.as_str()
            || q.license != c.snapshot.attribution.license
            || c.user_id != p.user_id
            || c.tenant_id != tenant
            || c.client_id != r.get::<Option<String>, _>(5)
            || c.grant_id != r.get::<Option<String>, _>(6)
        {
            return Err(changed());
        }
        if r.get::<&str, _>(2) == "approved" {
            let receipt: PublicDeckDetail = parse(r.get(3))?;
            Self::visible_detail(
                &mut tx,
                CatalogViewer::Account { user_id: &p.user_id },
                &receipt.public_deck_id,
                Some(receipt.public_version),
            )
            .await?
            .ok_or_else(missing)?;
            return Ok(receipt);
        }
        let now = Self::asset_now(&mut tx).await?;
        if r.get::<&str, _>(2) != "pending" || now >= r.get::<i64, _>(4) {
            return Err(changed());
        }
        if let (Some(client), Some(grant)) = (&c.client_id, &c.grant_id) {
            Self::check_proposal_grant(&mut tx, tenant, p, client, grant).await?;
        }
        let cards = Self::source_cards(&mut tx, tenant, &c.source_deck_id, c.source_deck_revision, &c.cards).await?;
        let attribution = &c.snapshot.attribution;
        // 旧待审快照可能缺少便携来源，不能在本人确认后改写摘要来补署名。
        let mut notices = Vec::new();
        for (origin, previous) in Self::inherited_attributions(&mut tx, tenant, &c.source_deck_id, &cards).await? {
            let notice = inherited_notice(&mut tx, tenant, &c.source_deck_id, origin, previous).await?;
            if !attribution.credits.contains(&notice.credits)
                || !attribution.rights_statement.contains(&notice.rights_statement)
                || !attribution.modification_note.contains(&notice.modification_note)
                || notice.sources.iter().any(|s| !attribution.sources.contains(s))
            {
                return Err(changed());
            }
            notices.push(notice);
        }
        let privacy = workspace_privacy(&mut tx, tenant, &p.user_id, base).await?;
        validate(&privacy, &mut tx, &c.snapshot, &c.cards, &notices).await?;
        Self::check_target(&mut tx, p, &c).await?;
        if !recordings_ready && snapshot_recordings(&c.snapshot).next().is_some() {
            return Err(CoreError::Conflict("pronunciation media has not been prepared".into()));
        }
        let author = &c.snapshot.attribution.author.public_author_id;
        let valid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM community_author_bindings b
             JOIN community_authors a ON a.public_author_id=b.public_author_id
             WHERE b.tenant_id=$1
             AND b.user_id=$2
             AND b.public_author_id=$3
             AND a.banned=0",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(author)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if valid != 1 {
            return Err(forbidden());
        }
        let (id, version) = match c.target {
            PublicationTarget::Publish {} => {
                let id = new_id();
                sqlx::query(
                    "INSERT INTO community_catalog(public_deck_id,public_author_id,current_version,visibility)
             VALUES($1,$2,1,'published')",
                )
                .bind(&id)
                .bind(author)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                sqlx::query(
                    "INSERT INTO community_source_decks(public_deck_id,tenant_id,source_deck_id) VALUES($1,$2,$3)",
                )
                .bind(&id)
                .bind(tenant)
                .bind(&c.source_deck_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                (id, 1)
            }
            PublicationTarget::Update { public_deck_id, expected_version } => {
                let next = expected_version.checked_add(1).ok_or_else(changed)?;
                let updated = sqlx::query(
                    "UPDATE community_catalog
             SET current_version=current_version+1
             WHERE public_deck_id=$1
             AND current_version=$2
             AND visibility='published'
             AND taken_down=0",
                )
                .bind(&public_deck_id)
                .bind(i64::from(expected_version))
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                if updated.rows_affected() != 1 {
                    return Err(changed());
                }
                (public_deck_id, next)
            }
        };
        sqlx::query(
            "INSERT INTO community_versions(public_deck_id,public_version,snapshot_json,published_at_ms)
             VALUES($1,$2,$3,$4)",
        )
        .bind(&id)
        .bind(i64::from(version))
        .bind(json(&c.snapshot)?)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if version > 1 {
            Self::resolve_changed_card_reports(&mut tx, &id, version, &c.snapshot, &c.cards).await?;
        }
        let receipt = Self::visible_detail(&mut tx, CatalogViewer::Account { user_id: &p.user_id }, &id, Some(version))
            .await?
            .ok_or_else(missing)?;
        sqlx::query("UPDATE community_proposals SET status='approved',receipt_json=$2 WHERE proposal_id=$1")
            .bind(&q.proposal_id)
            .bind(json(&receipt)?)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(receipt)
    }
    async fn reject(&self, tenant: &str, p: &Principal, id: &str) -> CoreResult<()> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let r = sqlx::query(
            "UPDATE community_proposals
             SET status='rejected'
             WHERE tenant_id=$1
             AND user_id=$2
             AND proposal_id=$3
             AND status='pending'",
        )
        .bind(tenant)
        .bind(&p.user_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if r.rows_affected() != 1 {
            return Err(missing());
        }
        tx.commit().await.map_err(db)
    }
    async fn unpublish(&self, tenant: &str, p: &Principal, q: &CommunityUnpublish) -> CoreResult<()> {
        let mut tx = self.community_workspace(tenant, p, Access::Publication).await?;
        let r = sqlx::query(
            "UPDATE community_catalog
             SET visibility='unpublished'
             WHERE public_deck_id=$1
             AND current_version=$2
             AND visibility='published'
             AND public_deck_id IN (SELECT public_deck_id
             FROM community_source_decks
             WHERE tenant_id=$3)",
        )
        .bind(&q.public_deck_id)
        .bind(i64::from(q.expected_version))
        .bind(tenant)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if r.rows_affected() != 1 {
            return Err(changed());
        }
        tx.commit().await.map_err(db)
    }
    async fn fork_with_recordings(
        &self,
        tenant: &str,
        p: &Principal,
        q: &CommunityFork,
        card_write_limit: Option<i64>,
        public_base_url: Option<&str>,
        recordings_ready: bool,
    ) -> CoreResult<CommunityForkReceipt> {
        let mut tx = self.community_workspace(tenant, p, Access::Fork).await?;
        let d = Self::visible_fork_source(&mut tx, p, &q.public_deck_id, q.public_version).await?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT f.deck_id
             FROM community_forks f JOIN decks d ON d.tenant_id=f.tenant_id AND d.id=f.deck_id
             WHERE f.tenant_id=$1 AND f.public_deck_id=$2 AND f.public_version=$3
             AND NOT EXISTS (SELECT 1 FROM community_fork_updates u WHERE u.tenant_id=f.tenant_id AND u.deck_id=f.deck_id)
             ORDER BY f.deck_id LIMIT 1",
        )
        .bind(tenant)
        .bind(&q.public_deck_id)
        .bind(i64::from(q.public_version))
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let deck_id = match existing {
            Some(id) => id,
            None => {
                if !recordings_ready && snapshot_recordings(&d.snapshot).next().is_some() {
                    return Err(CoreError::Conflict("pronunciation media has not been prepared".into()));
                }
                Self::measure_fork_writes(&mut tx, tenant, d.snapshot.cards.len() as i64, card_write_limit).await?;
                Self::copy_snapshot(&mut tx, tenant, &d, public_base_url).await?
            }
        };
        let added =
            sqlx::query("INSERT INTO community_additions(public_deck_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(&q.public_deck_id)
                .bind(&p.user_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        if added.rows_affected() == 1 {
            sqlx::query("UPDATE community_catalog SET added_by_count=added_by_count+1 WHERE public_deck_id=$1")
                .bind(&q.public_deck_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        Self::advance_subscription(&mut tx, &p.user_id, q).await?;
        tx.commit().await.map_err(db)?;
        Ok(CommunityForkReceipt { public_deck_id: q.public_deck_id.clone(), public_version: q.public_version, deck_id })
    }
    async fn fork_recording_source(
        &self, tenant: &str, p: &Principal, q: &CommunityFork,
    ) -> CoreResult<PublicDeckDetail> {
        let mut tx = self.community_workspace(tenant, p, Access::Fork).await?;
        let target = Self::visible_fork_source(&mut tx, p, &q.public_deck_id, q.public_version).await?;
        tx.commit().await.map_err(db)?;
        Ok(target)
    }

    async fn fork_update_recording_source(
        &self, tenant: &str, p: &Principal, q: &CommunityForkUpdate,
    ) -> CoreResult<Option<PublicDeckDetail>> {
        self.find_fork_update_recording_source(tenant, p, q).await
    }

    async fn current_fork(
        &self, tenant: &str, p: &Principal, id: &str, deck: Option<&str>,
    ) -> CoreResult<Option<CommunityForkReceipt>> {
        self.find_fork(tenant, p, id, deck).await
    }

    async fn fork_diff(
        &self, tenant: &str, p: &Principal, query: &CommunityForkDiffQuery, public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkDiff> {
        self.diff_fork_update(tenant, p, query, public_base_url).await
    }

    async fn fork_overlap(&self, tenant: &str, p: &Principal, command: &CommunityFork) -> CoreResult<CommunityForkOverlap> {
        self.check_fork_overlap(tenant, p, command).await
    }

    async fn update_fork_with_recordings(
        &self, tenant: &str, p: &Principal, q: &CommunityForkUpdate,
        card_write_limit: Option<i64>, public_base_url: Option<&str>, recordings_ready: bool,
    ) -> CoreResult<CommunityForkUpdateReceipt> {
        self.apply_fork_update(tenant, p, q, card_write_limit, public_base_url, recordings_ready).await
    }

    async fn hydrate_historical_fork_credits(&self, tenant: &str, cards: &mut [Card]) -> CoreResult<()> {
        Repo::hydrate_historical_fork_credits(self, tenant, cards).await
    }
}
type ProjectedTitle<'a> = (&'a str, Option<&'a str>, Option<&'a AssetRef>);

fn split_face(blocks: &[PublicBlock]) -> (Option<ProjectedTitle<'_>>, Option<&str>, &[PublicBlock]) {
    use memoswish_core::content_validation::{MAX_SUBTITLE_CHARS, MAX_TITLE_CHARS};
    let mut remaining = blocks;
    let mut take_text = |limit, allow_title| match remaining.split_first() {
        Some((PublicBlock::Text { text, lang: None, title_lang, pronunciation_audio }, rest))
            if (allow_title || title_lang.is_none()) && !text.trim().is_empty() && text.chars().count() <= limit => {
            remaining = rest;
            Some((text.as_str(), title_lang.as_deref(), pronunciation_audio.as_ref()))
        }
        _ => None,
    };
    let title = take_text(MAX_TITLE_CHARS, true);
    let subtitle = title.and_then(|_| take_text(MAX_SUBTITLE_CHARS, false)).map(|(text, _, _)| text);
    (title, subtitle, remaining)
}

fn private_card_faces(card: &PublicCardSnapshot, snapshot_title: &str) -> CoreResult<(CardFace, CardFace)> {
    Ok((private_face(&card.front, snapshot_title)?, private_face(&card.back, "")?))
}

fn private_face(blocks: &[PublicBlock], fallback: &str) -> CoreResult<CardFace> {
    use memoswish_core::content_validation::MAX_TITLE_CHARS;

    let (title, subtitle, remaining) = split_face(blocks);
    let (title, title_lang, title_pronunciation_audio) = title.map_or_else(
        || (fallback.trim().chars().take(MAX_TITLE_CHARS).collect(), None, None),
        |(text, lang, audio)| (text.to_owned(), lang.map(str::to_owned), audio.cloned().map(Some)),
    );
    Ok(CardFace { title, title_lang, title_pronunciation_audio, subtitle: subtitle.map(str::to_owned), blocks: parse(&json(&remaining)?)? })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn private_text_pattern(text: &str) -> bool {
        crate::community::privacy::private_text_pattern(text, None)
    }
    #[test]
    fn fork_preserves_structured_and_long_blocks_when_front_has_no_title() {
        let code =
            PublicBlock::Code { language: "rust".into(), source: "fn main() {}".into(), highlight_lines: vec![1] };
        let long_text = PublicBlock::Text { text: "长".repeat(300), lang: None, title_lang: None, pronunciation_audio: None };
        for blocks in [vec![], vec![code], vec![long_text]] {
            let face = private_face(&blocks, "Snapshot title").unwrap();
            assert_eq!(face.title, "Snapshot title");
            assert_eq!(json(&face.blocks).unwrap(), json(&blocks).unwrap());
        }
    }

    #[test]
    fn scanner_recognizes_issued_credentials_and_ignores_labels_and_position_codes() {
        for text in ["0", "17", "20261206", "CC-BY-SA-4.0", "original", "mathematics", "lts_at_example", "ltk_example"]
        {
            assert!(!private_text_pattern(text));
        }
        let source = |s: &str| private_source_id(ContentProvenance { source_id: Some(s.into()), ..Default::default() });
        for value in ["0", "20261206120000", "anki:0", "CC-BY-SA-4.0", "rights", "private-import-identity"] {
            assert_eq!(source(value), None);
        }
        assert_eq!(source("anki:1700000000000").as_deref(), Some("anki:1700000000000"));
        let mut asset = examples::sample_tts_asset();
        for placeholder in ["", "/", "https://", "https:///"] {
            asset.url = placeholder.into();
            let mut values = HashSet::new();
            record_asset(&mut values, &asset);
            assert!(!values.contains(placeholder));
        }
        let secret = format!("{}Ab0", "Ab9_".repeat(10));
        for token in [
            format!("ltk_{}", "abcd0123".repeat(8)),
            format!("lto_rt_{secret}"),
            format!("lts_at_{secret}"),
            format!("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0.{secret}"),
        ] {
            assert!(private_text_pattern(&format!("凭据「{token}」")));
        }
    }

    #[test]
    fn sanitizer_preserves_all_public_blocks_and_removes_embedded_asset_locations() {
        assert!(!private_text_pattern("metadata: original examples"));
        assert!(!private_text_pattern("data: a list of numbers"));
        assert!(private_text_pattern("embedded data:image/png;base64,AA=="));
        assert!(private_text_pattern("data:,hello"));
        let snapshot: PublicDeckSnapshot = serde_json::from_value(
            examples::all_fixtures().into_iter().find(|f| f.0 == "public-deck-snapshot").unwrap().1,
        )
        .unwrap();
        let card = &snapshot.cards[0];
        let [PublicBlock::Text { text: title, title_lang, .. }, front @ ..] = card.front.as_slice() else {
            panic!("expected a public title");
        };
        let public = front.iter().chain(&card.back).cloned().collect::<Vec<_>>();
        let mut blocks: Vec<ContentBlock> = parse(&json(&public).unwrap()).unwrap();
        let mut asset = examples::sample_tts_asset();
        asset.url = "https://example.com/private-download".into();
        blocks.push(ContentBlock::text(&asset.url));
        blocks.push(ContentBlock::Image { asset: asset.clone(), alt: "private".into() });
        blocks.push(ContentBlock::Link { url: asset.url.clone(), title: None });
        let mut omitted = vec![];
        let sanitized = sanitize_face(
            &CardFace { title: title.clone(), title_lang: title_lang.clone(), title_pronunciation_audio: None, subtitle: Some("Subtitle".into()), blocks },
            &SnapshotPrivacy::new(HashSet::from([asset.url.clone(), asset.key.clone()]), None).unwrap(),
            &mut omitted,
        )
        .unwrap();
        assert_eq!(
            sanitized[..2],
            [card.front[0].clone(), PublicBlock::Text { text: "Subtitle".into(), lang: None, title_lang: None, pronunciation_audio: None }]
        );
        assert_eq!(sanitized[2..], public);
        assert_eq!(omitted, ["private reference", "image", "link"]);
    }
}
