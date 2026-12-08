// 加入提示只比较目标工作区中可归属于当前账户的卡组。
use super::*;
use std::collections::HashMap;

const CARD_SCAN_LIMIT: i64 = 2_000;
const CARD_TEXT_LIMIT: i64 = 16 * 1024;
const MATCH_LIMIT: usize = 10;

fn normalized_prose(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn command_tokens(value: &str) -> String {
    let value = value.trim();
    // 引号、转义和分行可能改变 shell 语义，只有简单命令折叠空白。
    if value.contains(['\'', '"', '\\', '\n', '\r', '`', '#', '$']) {
        value.to_owned()
    } else {
        value.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn face_key(face: &CardFace) -> String {
    let mut pieces: Vec<_> =
        std::iter::once(&face.title).chain(face.subtitle.iter()).map(|text| normalized_prose(text)).collect();
    for block in &face.blocks {
        pieces.push(match block {
            ContentBlock::Text { text, .. } | ContentBlock::Quote { text, .. } => normalized_prose(text),
            ContentBlock::Code { source, .. } => format!("\0{}", command_tokens(source)),
            ContentBlock::Math { latex, .. } => format!("\0{latex}"),
            ContentBlock::List { items, .. } => normalized_prose(&items.join(" ")),
            ContentBlock::Table { header, rows } => normalized_prose(
                &std::iter::once(header).chain(rows).map(|row| row.join(" | ")).collect::<Vec<_>>().join("\n"),
            ),
            ContentBlock::Image { .. } | ContentBlock::Link { .. } => continue,
        });
    }
    pieces.retain(|text| !text.is_empty());
    pieces.join(" ")
}

#[derive(PartialEq, Eq, Hash)]
enum Key {
    Faces(String, String),
    Command(String),
}

fn keys<'a>(front: &'a CardFace, back: &'a CardFace) -> impl Iterator<Item = Key> + 'a {
    let (prompt, answer) = (face_key(front), face_key(back));
    let pair = (!prompt.is_empty() && !answer.is_empty()).then_some(Key::Faces(prompt, answer));
    let commands = front.blocks.iter().chain(&back.blocks).filter_map(|block| match block {
        ContentBlock::Code { language, source, .. }
            if matches!(
                language.to_ascii_lowercase().as_str(),
                "sh" | "shell" | "bash" | "zsh" | "fish" | "shellscript"
            ) && !source.trim().is_empty() =>
        {
            Some(Key::Command(command_tokens(source)))
        }
        _ => None,
    });
    pair.into_iter().chain(commands)
}

type OverlapDecks = HashMap<String, (String, bool, HashSet<usize>)>;

impl Repo {
    pub(super) async fn check_fork_overlap(
        &self,
        tenant: &str,
        p: &Principal,
        q: &CommunityFork,
    ) -> CoreResult<CommunityForkOverlap> {
        let mut tx = self.community_workspace(tenant, p, Access::Fork).await?;
        let target = Self::visible_detail(
            &mut tx,
            CatalogViewer::Account { user_id: &p.user_id },
            &q.public_deck_id,
            Some(q.public_version),
        )
        .await?
        .ok_or_else(missing)?;
        let mut incoming = HashMap::<Key, Vec<usize>>::new();
        for (i, card) in target.snapshot.cards.iter().enumerate() {
            let (front, back) = private_card_faces(card, &target.snapshot.title)?;
            for key in keys(&front, &back) {
                incoming.entry(key).or_default().push(i);
            }
        }

        // 同源查询使用副本和发布的持久关系，独立于有界的内容扫描。
        let owner = deck_owner_sql();
        let lineage: Vec<(String, String)> = sqlx::query_as(&format!(
            "WITH lineage(deck_id) AS (
                SELECT deck_id FROM community_forks WHERE tenant_id=$1 AND public_deck_id=$2
                UNION
                SELECT source_deck_id FROM community_source_decks WHERE tenant_id=$1 AND public_deck_id=$2
             )
             SELECT d.id,d.title FROM lineage l JOIN decks d ON d.tenant_id=$1 AND d.id=l.deck_id
             WHERE {owner}=$3 ORDER BY d.id LIMIT $4",
        ))
        .bind(tenant)
        .bind(&q.public_deck_id)
        .bind(&p.user_id)
        .bind(MATCH_LIMIT as i64 + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let mut decks: OverlapDecks =
            lineage.into_iter().map(|(id, title)| (id, (title, true, HashSet::new()))).collect();
        let bytes = if <Db as sqlx::Database>::NAME == "PostgreSQL" {
            "octet_length(CAST(c.body AS TEXT))"
        } else {
            "length(CAST(c.body AS BLOB))"
        };
        let sql = format!(
            "WITH candidates AS (
                SELECT c.id,c.deck_id,c.body,c.created_at,c.publication,d.title
                FROM cards c JOIN decks d ON d.tenant_id=c.tenant_id AND d.id=c.deck_id
                WHERE c.tenant_id=$1 AND {owner}=$2
                ORDER BY c.created_at DESC,c.id DESC LIMIT $3
             )
             SELECT c.deck_id,c.title,c.publication,
                CASE WHEN (c.publication IS NULL OR c.publication='published') AND {bytes} <= $4
                     THEN CAST(c.body AS TEXT) END
             FROM candidates c
             ORDER BY c.created_at DESC,c.id DESC",
        );
        let candidates: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(&sql)
            .bind(tenant)
            .bind(&p.user_id)
            .bind(CARD_SCAN_LIMIT + 1)
            .bind(CARD_TEXT_LIMIT)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        let mut scan_limited = candidates.len() > CARD_SCAN_LIMIT as usize;
        // 额外一行只用于标记达到扫描上限。
        for (deck, title, publication, raw) in candidates.into_iter().take(CARD_SCAN_LIMIT as usize) {
            if publication.as_deref().is_some_and(|status| status != "published") {
                continue;
            }
            let Some(raw) = raw else {
                scan_limited = true;
                continue;
            };
            let card: Card = parse(&raw)?;
            let overlap: HashSet<_> =
                keys(&card.front, &card.back).filter_map(|key| incoming.get(&key)).flatten().copied().collect();
            if !overlap.is_empty() {
                decks.entry(deck).or_insert_with(|| (title, false, HashSet::new())).2.extend(overlap);
            }
        }
        let count = target.snapshot.cards.len();
        let mut decks: Vec<_> = decks
            .into_iter()
            .filter(|(_, (_, same, matching))| *same || !matching.is_empty() && matching.len() * 2 >= count)
            .map(|(deck_id, (title, same_lineage, matching))| CommunityOverlapDeck {
                deck_id,
                title,
                same_lineage,
                matching_cards: matching.len() as u32,
            })
            .collect();
        decks.sort_by(|a, b| {
            b.same_lineage
                .cmp(&a.same_lineage)
                .then_with(|| b.matching_cards.cmp(&a.matching_cards))
                .then_with(|| a.deck_id.cmp(&b.deck_id))
        });
        let more_matches = decks.len() > MATCH_LIMIT;
        decks.truncate(MATCH_LIMIT);
        Ok(CommunityForkOverlap { target_card_count: count as u32, decks, scan_limited, more_matches })
    }
}
