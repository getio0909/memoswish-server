//! 双库共享的卡组进度读取与恢复，沿用学习控制的授权和锁。
macro_rules! progress_impl {
    ($repo:ty, $db:ty, $row:expr, $time:expr, $source:literal) => {
        const _: () = {
            use memoswish_core::{CoreError, CoreResult, Permission, Principal, progress::ProgressRepo};
            use memoswish_protocol::{CardProgress, DeckProgress, DeckProgressReceipt};
            use sqlx::Row;
            use crate::feed_issuance::db_error;

            impl $repo {
                async fn progress_deck_tx(tx: &mut sqlx::Transaction<'_, $db>, tenant: &str, deck: &str) -> CoreResult<()> {
                    let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decks WHERE tenant_id=$1 AND id=$2")
                        .bind(tenant).bind(deck).fetch_one(&mut **tx).await.map_err(db_error)?;
                    if known == 0 { return Err(CoreError::NotFound("deck".into())); }
                    Ok(())
                }
            }
            #[async_trait::async_trait]
            impl ProgressRepo for $repo {
                async fn deck_progress(&self, p: &Principal, deck: &str) -> CoreResult<DeckProgress> {
                    let mut tx = self.controls_tx(&p.tenant_id, p, false).await?;
                    Self::progress_deck_tx(&mut tx, &p.tenant_id, deck).await?;
                    // 序号与不含归档卡片的可移植导出一致：同样的可见范围和顺序。
                    let drafts = p.can(Permission::ContentWrite);
                    let listed: Vec<String> = sqlx::query_scalar("SELECT id FROM cards WHERE tenant_id=$1 AND deck_id=$2 AND (publication='published' OR ($3 AND publication<>'archived')) ORDER BY created_at,id")
                        .bind(&p.tenant_id).bind(deck).bind(drafts).fetch_all(&mut *tx).await.map_err(db_error)?;
                    let positions: std::collections::HashMap<&str, u32> = listed.iter().map(String::as_str).zip(0..).collect();
                    let paused: Vec<String> = sqlx::query_scalar("SELECT l.card_id FROM learner_card_controls l JOIN cards c ON c.tenant_id=l.tenant_id AND c.id=l.card_id WHERE l.tenant_id=$1 AND l.user_id=$2 AND c.deck_id=$3 AND l.suspended=1")
                        .bind(&p.tenant_id).bind(&p.user_id).bind(deck).fetch_all(&mut *tx).await.map_err(db_error)?;
                    let mut paused: std::collections::BTreeSet<String> = paused.into_iter().collect();
                    let rows = sqlx::query("SELECT m.* FROM memory_states m JOIN cards c ON c.tenant_id=m.tenant_id AND c.id=m.card_id WHERE m.tenant_id=$1 AND m.user_id=$2 AND c.deck_id=$3 ORDER BY m.card_id")
                        .bind(&p.tenant_id).bind(&p.user_id).bind(deck).fetch_all(&mut *tx).await.map_err(db_error)?;
                    let mut cards = Vec::with_capacity(rows.len());
                    for row in &rows {
                        let state: memoswish_core::repo::MemoryState = ($row)(row)?;
                        let suspended = paused.remove(&state.card_id);
                        let Some(position) = positions.get(state.card_id.as_str()).copied() else { continue };
                        // 只出现过、没有复习也没有收藏或暂停的卡片等同于新卡。
                        if state.reps == 0 && !state.starred && !suspended { continue; }
                        let reviewed = state.reps > 0;
                        cards.push(CardProgress {
                            card_id: state.card_id,
                            position: Some(position),
                            stability: state.stability,
                            difficulty: state.difficulty,
                            reps: state.reps,
                            lapses: state.lapses,
                            exposures: state.exposures,
                            last_review: state.last_review.filter(|_| reviewed),
                            due: state.due.filter(|_| reviewed),
                            last_rating: state.last_rating.filter(|_| reviewed),
                            starred: state.starred,
                            suspended,
                        });
                    }
                    cards.extend(paused.into_iter().filter_map(|card_id| {
                        let position = Some(*positions.get(card_id.as_str())?);
                        Some(CardProgress { card_id, position, suspended: true, ..Default::default() })
                    }));
                    Ok(DeckProgress { card_count: Some(listed.len() as u32), cards })
                }
                async fn restore_deck_progress(&self, p: &Principal, deck: &str, progress: &DeckProgress) -> CoreResult<DeckProgressReceipt> {
                    memoswish_core::progress::validate(progress, chrono::Utc::now())?;
                    let mut tx = self.controls_tx(&p.tenant_id, p, true).await?;
                    Self::progress_deck_tx(&mut tx, &p.tenant_id, deck).await?;
                    // 导入会给卡片换新 ID，并在来源信息中保留包内的原 ID。
                    let mut ids = std::collections::HashMap::<String, String>::new();
                    for row in sqlx::query($source).bind(&p.tenant_id).bind(deck).fetch_all(&mut *tx).await.map_err(db_error)? {
                        let id: String = row.get("id");
                        if let Some(source) = row.get::<Option<String>, _>("source") { ids.entry(source).or_insert_with(|| id.clone()); }
                        ids.insert(id.clone(), id);
                    }
                    // 在这里已经收藏的卡片保持收藏。
                    let favorites: std::collections::HashSet<String> = sqlx::query_scalar("SELECT card_id FROM personal_favorites WHERE tenant_id=$1 AND user_id=$2 AND starred=$3")
                        .bind(&p.tenant_id).bind(&p.user_id).bind(true).fetch_all(&mut *tx).await.map_err(db_error)?.into_iter().collect();
                    let mut restored = 0;
                    for card in &progress.cards {
                        let Some(id) = ids.get(&card.card_id) else { continue };
                        // 投影版本递增，使同时到达的复习重新读取。
                        let changed = sqlx::query("INSERT INTO memory_states(tenant_id,user_id,card_id,stability,difficulty,reps,lapses,exposures,last_review,due,starred,last_rating,projection_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,1) ON CONFLICT(tenant_id,user_id,card_id) DO UPDATE SET stability=excluded.stability,difficulty=excluded.difficulty,reps=excluded.reps,lapses=excluded.lapses,exposures=excluded.exposures,last_review=excluded.last_review,due=excluded.due,starred=(memory_states.starred OR excluded.starred),last_rating=excluded.last_rating,projection_version=memory_states.projection_version+1 WHERE memory_states.reps=0")
                            .bind(&p.tenant_id).bind(&p.user_id).bind(id).bind(card.stability).bind(card.difficulty)
                            .bind(i64::from(card.reps)).bind(i64::from(card.lapses)).bind(i64::from(card.exposures))
                            .bind(($time)(card.last_review)).bind(($time)(card.due)).bind(card.starred || favorites.contains(id)).bind(card.last_rating.map(i64::from))
                            .execute(&mut *tx).await.map_err(db_error)?.rows_affected();
                        if changed == 0 { continue; }
                        restored += 1;
                        if card.starred && !favorites.contains(id) {
                            sqlx::query("INSERT INTO personal_favorites(tenant_id,user_id,card_id,starred,revision) VALUES($1,$2,$3,$4,1) ON CONFLICT(tenant_id,user_id,card_id) DO UPDATE SET starred=excluded.starred,revision=personal_favorites.revision+1")
                                .bind(&p.tenant_id).bind(&p.user_id).bind(id).bind(true).execute(&mut *tx).await.map_err(db_error)?;
                        }
                        if card.suspended {
                            sqlx::query("INSERT INTO learner_card_controls(tenant_id,user_id,card_id,revision,suspended) VALUES($1,$2,$3,1,1) ON CONFLICT(tenant_id,user_id,card_id) DO UPDATE SET revision=learner_card_controls.revision+1,suspended=1,buried_until_ms=NULL")
                                .bind(&p.tenant_id).bind(&p.user_id).bind(id).execute(&mut *tx).await.map_err(db_error)?;
                        }
                    }
                    if restored > 0 { Self::controls_bump_tx(&mut tx, &p.tenant_id, &p.user_id).await?; }
                    tx.commit().await.map_err(db_error)?;
                    Ok(DeckProgressReceipt { restored, skipped: progress.cards.len() as u32 - restored })
                }
            }
        };
    };
}
pub(crate) use progress_impl;
