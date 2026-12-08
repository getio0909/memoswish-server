// 预览和应用均读取同一工作区内的副本，并共用更新计划。
enum Change {
    Add(Box<Card>),
    Edit(Box<Card>, Box<Card>),
    Archive(Box<Card>),
    Keep(Option<String>),
}

struct UpdatePlan {
    // 新版项按发布顺序排列，未匹配旧项随后排列。
    changes: Vec<(usize, Change)>,
    map: CardMap,
    unchanged: u32,
    legacy_untracked: bool,
    token: String,
}

fn is_clean(card: &Card, binding: &Binding) -> bool {
    card.revision == binding.revision && memoswish_core::content_lifecycle::published(card)
}

async fn plan_update(
    tx: &mut Tx<'_>,
    tenant: &str,
    q: &CommunityForkUpdate,
    version: u32,
    raw_map: Option<String>,
    projection: &Projection<'_>,
) -> CoreResult<UpdatePlan> {
    // 旧版可已下架，仅用于匹配。预览内容只来自现有私有卡和可见目标版。
    let raw: String = sqlx::query_scalar(
        "SELECT snapshot_json FROM community_versions WHERE public_deck_id=$1 AND public_version=$2",
    )
    .bind(&q.public_deck_id)
    .bind(i64::from(version))
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let previous: PublicDeckSnapshot = parse(&raw)?;
    let legacy_untracked = raw_map.is_none();
    let mut prior: CardMap = match raw_map {
        Some(raw) => parse(&raw)?,
        None => vec![None; previous.cards.len()],
    };
    if prior.len() != previous.cards.len() {
        return Err(CoreError::internal("invalid community fork card map"));
    }
    let next = &projection.snapshot.cards;
    let old_ids = report_source_ids(tx, &q.public_deck_id, version, prior.len()).await?;
    let new_ids = report_source_ids(tx, &q.public_deck_id, q.public_version, next.len()).await?;
    let (matches, ambiguous) = match_versions(&previous.cards, next, &old_ids, &new_ids);
    let mut current = HashMap::new();
    let bindings: Vec<_> = prior.iter().flatten().collect();
    if !bindings.is_empty() {
        let mut query = sqlx::QueryBuilder::<Db>::new("SELECT CAST(body AS TEXT) FROM cards WHERE tenant_id=");
        query.push_bind(tenant).push(" AND deck_id=").push_bind(&q.deck_id).push(" AND id IN (");
        let mut values = query.separated(",");
        for binding in bindings {
            values.push_bind(&binding.card_id);
        }
        values.push_unseparated(")");
        for raw in query.build_query_scalar::<String>().fetch_all(&mut **tx).await.map_err(db)? {
            let card: Card = parse(&raw)?;
            current.insert(card.id.clone(), card);
        }
    }
    // 同一版本和编辑基线的分页与确认共用指纹，不包含时间或新建卡片 ID。
    let revisions: Vec<_> = prior
        .iter()
        .flatten()
        .map(|b| (&b.card_id, b.revision, current.get(&b.card_id).map(|card| card.revision)))
        .collect();
    let token = sha256_hex(
        json(&(
            tenant,
            &q.deck_id,
            &q.public_deck_id,
            version,
            q.public_version,
            legacy_untracked,
            revisions,
            &matches,
            &ambiguous,
        ))?
        .as_bytes(),
    );
    let mut plan = UpdatePlan { changes: vec![], map: vec![None; next.len()], unchanged: 0, legacy_untracked, token };
    let now = Utc::now();
    for (index, old) in matches.into_iter().enumerate() {
        let desired = projection.card(index, tenant, &q.deck_id, now)?;
        let Some(binding) = old.and_then(|i| prior[i].take()) else {
            plan.changes.push((index, Change::Add(Box::new(desired))));
            continue;
        };
        match current.remove(&binding.card_id) {
            Some(card) if is_clean(&card, &binding) => {
                if card.front == desired.front
                    && card.back == desired.back
                    && card.language == desired.language
                    && card.tags == desired.tags
                {
                    plan.unchanged += 1;
                    plan.map[index] = Some(binding);
                } else {
                    plan.changes.push((index, Change::Edit(Box::new(card), Box::new(desired))));
                }
            }
            local => {
                plan.map[index] = Some(binding);
                plan.changes.push((index, Change::Keep(local.map(|card| card.front.title))));
            }
        }
    }
    for (index, binding) in prior.into_iter().enumerate().filter_map(|(i, b)| b.map(|b| (i, b))) {
        let action = match current.remove(&binding.card_id) {
            Some(card) if !ambiguous[index] && is_clean(&card, &binding) => Change::Archive(Box::new(card)),
            local => Change::Keep(local.map(|card| card.front.title)),
        };
        plan.changes.push((index, action));
    }
    Ok(plan)
}

fn clip(value: &str, limit: usize) -> String {
    match value.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.into(),
    }
}

fn excerpt(text: &str, code: bool) -> CommunityDiffExcerpt {
    CommunityDiffExcerpt { text: clip(text, 320), code }
}

fn face_parts(face: &CardFace) -> Vec<ContentBlock> {
    std::iter::once(&face.title)
        .filter(|text| !text.is_empty())
        .map(|text| ContentBlock::Text { text: text.clone(), lang: face.title_lang.clone(), pronunciation_audio: face.title_pronunciation_audio.clone() })
        .chain(face.subtitle.iter().filter(|text| !text.is_empty()).map(ContentBlock::text))
        .chain(face.blocks.iter().cloned())
        .collect()
}

fn pronunciation_lang(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text { lang, .. } | ContentBlock::Quote { lang, .. } => lang.as_deref(),
        _ => None,
    }
}

fn excerpts(blocks: &[ContentBlock], other: &[ContentBlock]) -> Vec<CommunityDiffExcerpt> {
    let mut items = Vec::new();
    for (index, block) in blocks.iter().enumerate().take(6) {
        items.push(match block {
            ContentBlock::Text { text, .. } => excerpt(text, crate::community::search_match::is_command_tag(text)),
            ContentBlock::Code { source, .. } => excerpt(source, true),
            ContentBlock::Math { latex, .. } => excerpt(latex, false),
            ContentBlock::Quote { text, source, .. } => {
                excerpt(&std::iter::once(text.as_str()).chain(source.as_deref()).collect::<Vec<_>>().join("\n"), false)
            }
            ContentBlock::List { items, .. } => excerpt(&items.join("\n"), false),
            ContentBlock::Table { header, rows } => excerpt(
                &std::iter::once(header).chain(rows).map(|row| row.join(" | ")).collect::<Vec<_>>().join("\n"),
                false,
            ),
            ContentBlock::Image { alt, .. } => excerpt(alt, false),
            ContentBlock::Link { title, .. } => excerpt(title.as_deref().unwrap_or(""), false),
        });
        if let Some(lang) = pronunciation_lang(block)
            && Some(lang) != other.get(index).and_then(pronunciation_lang)
        {
            items.push(excerpt(&format!("pronunciation: {lang}"), false));
        }
        items.extend(code_metadata(block, other.get(index)));
    }
    if blocks.len() > 6 {
        items.push(excerpt("…", false));
    }
    items
}

fn changed_text(before: &str, after: &str, code: bool) -> (Vec<CommunityDiffExcerpt>, Vec<CommunityDiffExcerpt>) {
    // 长文本优先保留第一处差异附近的内容。
    let shared = before.chars().zip(after.chars()).take_while(|(a, b)| a == b).count();
    let start = shared.saturating_sub(64);
    let show = |value: &str| {
        if start == 0 {
            return vec![excerpt(value, code)];
        }
        let offset = value.char_indices().nth(start).map_or(value.len(), |(i, _)| i);
        vec![CommunityDiffExcerpt { text: format!("…{}", clip(&value[offset..], 319)), code }]
    };
    (show(before), show(after))
}

fn code_metadata(block: &ContentBlock, other: Option<&ContentBlock>) -> Vec<CommunityDiffExcerpt> {
    let ContentBlock::Code { language, highlight_lines, .. } = block else { return vec![] };
    let mut items = Vec::new();
    if let Some(ContentBlock::Code { language: other_language, highlight_lines: other_lines, .. }) = other {
        if language != other_language {
            items.push(excerpt(&format!("language: {language}"), false));
        }
        if highlight_lines != other_lines {
            // 长列表从首个改动的行号附近开始显示。
            let shared = highlight_lines.iter().zip(other_lines).take_while(|(a, b)| a == b).count();
            let start = shared.saturating_sub(3);
            let prefix = if start == 0 { "" } else { "…" };
            items.push(excerpt(&format!("highlight lines: {prefix}{:?}", &highlight_lines[start..]), false));
        }
    } else {
        items.push(excerpt(&format!("language: {language}"), false));
        if !highlight_lines.is_empty() {
            items.push(excerpt(&format!("highlight lines: {highlight_lines:?}"), false));
        }
    }
    items
}

fn face_change(field: CommunityDiffFieldName, before: &CardFace, after: &CardFace) -> Option<CommunityDiffField> {
    if before == after {
        return None;
    }
    let (old, new) = (face_parts(before), face_parts(after));
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let old = &old[start..old.len() - tail];
    let new = &new[start..new.len() - tail];
    let (before, mut after) = match (old, new) {
        ([a @ ContentBlock::Code { source: before, .. }], [b @ ContentBlock::Code { source: after, .. }]) => {
            let (mut old, mut new) = if before == after { (vec![], vec![]) } else { changed_text(before, after, true) };
            old.extend(code_metadata(a, Some(b)));
            new.extend(code_metadata(b, Some(a)));
            (old, new)
        }
        ([ContentBlock::Text { text: before, lang: old_lang, .. }], [ContentBlock::Text { text: after, lang: new_lang, .. }])
            if old_lang == new_lang && before != after && !crate::community::search_match::is_command_tag(before)
                && !crate::community::search_match::is_command_tag(after) =>
        {
            changed_text(before, after, false)
        }
        _ => (excerpts(old, new), excerpts(new, old)),
    };
    if !old.iter().filter_map(ContentBlock::pronunciation_audio).eq(new.iter().filter_map(ContentBlock::pronunciation_audio))
    {
        after.push(excerpt("pronunciation audio changed", false));
    }
    Some(CommunityDiffField { field, before, after })
}

impl Change {
    fn entry(&self) -> CommunityDiffEntry {
        use CommunityDiffFieldName::*;
        let (kind, title) = match self {
            Self::Add(card) => (CommunityDiffKind::Added, Some(&card.front.title)),
            Self::Edit(card, _) => (CommunityDiffKind::Edited, Some(&card.front.title)),
            Self::Archive(card) => (CommunityDiffKind::Archived, Some(&card.front.title)),
            Self::Keep(title) => (CommunityDiffKind::KeptLocal, title.as_ref()),
        };
        let mut changes = Vec::new();
        if let Self::Edit(old, new) = self {
            changes.extend(face_change(Front, &old.front, &new.front));
            changes.extend(face_change(Back, &old.back, &new.back));
            if old.language != new.language {
                changes.push(CommunityDiffField {
                    field: Language,
                    before: vec![excerpt(&old.language, false)],
                    after: vec![excerpt(&new.language, false)],
                });
            }
            if old.tags != new.tags {
                let tags = |values: &[String]| vec![excerpt(&values.join(", "), false)];
                changes.push(CommunityDiffField { field: Tags, before: tags(&old.tags), after: tags(&new.tags) });
            }
        }
        CommunityDiffEntry { kind, title: title.map(|s| clip(s, 160)), changes }
    }
}

impl Repo {
    pub(super) async fn diff_fork_update(
        &self,
        tenant: &str,
        p: &Principal,
        query: &CommunityForkDiffQuery,
        public_base_url: Option<&str>,
    ) -> CoreResult<CommunityForkDiff> {
        let limit = query.limit.unwrap_or(10);
        let invalid = || CoreError::invalid("invalid community diff page");
        if !(1..=20).contains(&limit) {
            return Err(invalid());
        }
        let cursor = query
            .cursor
            .as_deref()
            .map(|cursor| {
                let (token, offset) = cursor.split_once(':').ok_or_else(invalid)?;
                if !hex_digest(token, 64) || offset.len() > 4 {
                    return Err(invalid());
                }
                Ok((token, offset.parse::<usize>().map_err(|_| invalid())?))
            })
            .transpose()?;
        let mut tx = self.community_workspace(tenant, p, Access::ForkUpdate).await?;
        let command = CommunityForkUpdate {
            deck_id: query.deck_id.clone(),
            public_deck_id: query.public_deck_id.clone(),
            public_version: query.public_version,
            preview_token: None,
        };
        let (target, from_version, raw_map) = update_base(&mut tx, tenant, p, &command).await?;
        if query.public_version <= from_version {
            return Err(changed());
        }
        let projection = Projection::new(&target, public_base_url)?;
        let plan = plan_update(&mut tx, tenant, &command, from_version, raw_map, &projection).await?;
        tx.commit().await.map_err(db)?;
        let offset = match cursor {
            Some((token, _)) if token != plan.token => return Err(changed()),
            Some((_, offset)) if offset == 0 || offset >= plan.changes.len() => return Err(invalid()),
            Some((_, offset)) => offset,
            None => 0,
        };
        let end = (offset + limit as usize).min(plan.changes.len());
        let mut result = CommunityForkDiff {
            from_version,
            preview_token: plan.token,
            added: 0,
            edited: 0,
            archived: 0,
            kept_local: 0,
            unchanged: plan.unchanged,
            legacy_untracked: plan.legacy_untracked,
            entries: plan.changes[offset..end].iter().map(|(_, change)| change.entry()).collect(),
            next_cursor: None,
        };
        for (_, change) in &plan.changes {
            match change {
                Change::Add(_) => result.added += 1,
                Change::Edit(..) => result.edited += 1,
                Change::Archive(_) => result.archived += 1,
                Change::Keep(_) => result.kept_local += 1,
            }
        }
        if end < plan.changes.len() {
            result.next_cursor = Some(format!("{}:{end}", result.preview_token));
        }
        Ok(result)
    }
}
