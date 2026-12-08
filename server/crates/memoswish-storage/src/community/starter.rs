// 起步内容直接写入公共投影，固定作品 ID 使重启及并发启动保持幂等。
use super::*;

fn lesson(
    id: &str,
    title: &str,
    language: &str,
    description: &str,
    cards: &[(&str, &str)],
) -> (String, PublicDeckSnapshot) {
    let text = |s: &str| vec![PublicBlock::Text { text: s.into(), lang: None, title_lang: None, pronunciation_audio: None }];
    let snapshot = PublicDeckSnapshot {
        title: title.into(),
        description: description.into(),
        language: language.into(),
        tags: vec!["starter".into()],
        difficulty: None,
        bgm_preset_id: None,
        cards: cards.iter().map(|(q, a)| PublicCardSnapshot { front: text(q), back: text(a) }).collect(),
        attribution: PublicAttribution {
            author: PublicAuthor { public_author_id: "starter-press".into(), pseudonym: "Memoswish".into() },
            license: CommunityLicense::CcBySa40,
            credits: "Memoswish".into(),
            sources: vec!["Original starter lesson".into()],
            rights_statement: "Original text released under CC BY-SA 4.0.".into(),
            modification_note: "First edition".into(),
            source_url: None,
        },
    };
    (id.into(), snapshot)
}
#[async_trait]
impl CommunityInstanceRepo for Repo {
    async fn admit_community_account(&self, account: &AccountPrincipal) -> CoreResult<()> {
        self.community_account(account).await?.commit().await.map_err(db)
    }
    async fn seed_community(&self) -> CoreResult<()> {
        let mut tx = self.lifecycle_tx(&[]).await?;
        sqlx::query("INSERT INTO community_authors(public_author_id) VALUES('starter-press') ON CONFLICT DO NOTHING")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let now = Self::asset_now(&mut tx).await?;
        for (id, s) in [
            lesson(
                "starter-paper-folds",
                "Paper folds",
                "en",
                "Count layers using a scrap of paper.",
                &[
                    (
                        "Fold a single sheet in half twice. How many layers meet at the center?",
                        "Four. Each fold doubles the previous stack.",
                    ),
                    (
                        "A folded strip has eight layers. Unfold it once. How many layers remain?",
                        "Four. Opening one fold halves the stack.",
                    ),
                ],
            ),
            lesson(
                "starter-grid-walk",
                "在方格纸上散步",
                "zh",
                "用两张卡练习描述路线。",
                &[
                    (
                        "从同一点出发，向东走两格，再向北走一格。回到原点最少走几格？",
                        "三格。向西两格、向南一格，顺序可以交换。",
                    ),
                    (
                        "向北一步、向东一步，与向东一步、向北一步，落点相同吗？",
                        "相同。两种走法都让横坐标和纵坐标各增加一格。",
                    ),
                ],
            ),
        ] {
            let new = sqlx::query(
                "INSERT INTO community_catalog(public_deck_id,public_author_id,current_version,visibility)
             VALUES($1,'starter-press',1,'published')
             ON CONFLICT DO NOTHING",
            )
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            if new.rows_affected() == 1 {
                sqlx::query(
                    "INSERT INTO community_versions(public_deck_id,public_version,snapshot_json,published_at_ms)
             VALUES($1,1,$2,$3)",
                )
                .bind(id)
                .bind(json(&s)?)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            }
        }
        tx.commit().await.map_err(db)
    }
}
