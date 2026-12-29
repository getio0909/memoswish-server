//! 双库共用候选查询形状，SQLx 负责方言绑定，既有转换器负责精确时间解析。

pub(crate) fn query_error(error: sqlx::Error) -> memoswish_core::CoreError {
    if crate::learning::retryable(&error) {
        // 复用事务路径的脱敏前分类，候选查询仍使用原有可重试范围。
        crate::feed_issuance::db_error(error)
    } else {
        memoswish_core::CoreError::internal(format!("database error: {error}"))
    }
}

macro_rules! feed_candidate_repo {
    ($repo:ty, $db:ty) => {
        fn feed_metadata_sql<'a>(tenant_id: &'a str, user_id: &'a str, deck_id: Option<&'a str>) -> sqlx::QueryBuilder<'a, $db> {
                let mut sql = sqlx::QueryBuilder::<$db>::new(
                    candidate_metadata_columns(),
                );
                sql.push(" FROM cards c LEFT JOIN memory_states m ON m.tenant_id=c.tenant_id AND m.card_id=c.id AND m.user_id=");
                sql.push_bind(user_id);
                sql.push(" LEFT JOIN learner_card_controls l ON l.tenant_id=c.tenant_id AND l.card_id=c.id AND l.user_id=").push_bind(user_id)
                    .push(" LEFT JOIN learner_deck_controls d ON d.tenant_id=c.tenant_id AND d.deck_id=c.deck_id AND d.user_id=").push_bind(user_id).push(" WHERE c.publication='published' AND c.tenant_id=").push_bind(tenant_id);
                if let Some(deck) = deck_id {
                    sql.push(" AND c.deck_id=").push_bind(deck);
                }
                sql.push(" ORDER BY c.created_at, c.id");
            sql
        }

        fn feed_summary_sql<'a>(tenant_id: &'a str, user_id: &'a str, deck_id: Option<&'a str>) -> sqlx::QueryBuilder<'a, $db> {
                let mut sql = sqlx::QueryBuilder::<$db>::new(
                    "SELECT COUNT(*) AS total, COALESCE(SUM(CASE WHEN m.reps>0 THEN 1 ELSE 0 END),0) AS seen, COALESCE(SUM(CASE WHEN m.starred THEN 1 ELSE 0 END),0) AS starred, CAST(COALESCE(SUM(m.exposures),0) AS BIGINT) AS exposures FROM cards c LEFT JOIN memory_states m ON m.tenant_id=c.tenant_id AND m.card_id=c.id AND m.user_id=",
                );
                sql.push_bind(user_id).push(" WHERE c.publication='published' AND c.tenant_id=").push_bind(tenant_id);
                if let Some(deck) = deck_id {
                    sql.push(" AND c.deck_id=").push_bind(deck);
                }
            sql
        }

        fn feed_starred_sql<'a>(tenant_id: &'a str, user_id: &'a str, deck_id: Option<&'a str>) -> sqlx::QueryBuilder<'a, $db> {
                let mut sql = sqlx::QueryBuilder::<$db>::new(
                    "SELECT c.body, m.last_review FROM memory_states m JOIN cards c ON c.tenant_id=m.tenant_id AND c.id=m.card_id WHERE c.publication='published' AND m.starred AND m.tenant_id=",
                );
                sql.push_bind(tenant_id).push(" AND m.user_id=").push_bind(user_id);
                if let Some(deck) = deck_id {
                    sql.push(" AND c.deck_id=").push_bind(deck);
                }
            sql
        }

        #[async_trait::async_trait]
        impl FeedCandidateRepo for $repo {
            async fn visit_feed_metadata(
                &self,
                tenant_id: &str,
                user_id: &str,
                deck_id: Option<&str>,
                visit: &mut (dyn FnMut(FeedCardMetadata) -> CoreResult<()> + Send),
            ) -> CoreResult<()> {
                let mut sql = feed_metadata_sql(tenant_id, user_id, deck_id);
                let query = sql.build();
                let mut rows = query.fetch(&self.pool);
                while let Some(row) = std::future::poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
                    let row = row.map_err(crate::feed_candidates::query_error)?;
                    visit(candidate_metadata(&row)?)?;
                }
                Ok(())
            }

            async fn deck_titles(&self, tenant_id: &str) -> CoreResult<std::collections::HashMap<String, String>> {
                let rows: Vec<(String, String)> = sqlx::query_as("SELECT id,title FROM decks WHERE tenant_id=$1")
                    .bind(tenant_id)
                    .fetch_all(&self.pool)
                    .await
                    .map_err(crate::feed_candidates::query_error)?;
                Ok(rows.into_iter().collect())
            }

            async fn hydrate_feed_cards(
                &self,
                tenant_id: &str,
                deck_id: Option<&str>,
                card_ids: &[String],
            ) -> CoreResult<Vec<Card>> {
                if card_ids.is_empty() {
                    return Ok(Vec::new());
                }
                let mut sql = sqlx::QueryBuilder::<$db>::new("SELECT body FROM cards WHERE publication='published' AND tenant_id=");
                sql.push_bind(tenant_id);
                if let Some(deck) = deck_id {
                    sql.push(" AND deck_id=").push_bind(deck);
                }
                // 单个 JSON 参数避免候选数量跨越数据库的绑定参数上限。
                sql.push(" AND id IN (").push(candidate_ids_sql());
                sql.push_bind(serde_json::json!(card_ids)).push("))");
                let rows = sql.build().fetch_all(&self.pool).await.map_err(crate::feed_candidates::query_error)?;
                let mut cards = rows.iter().map(candidate_card).collect::<CoreResult<Vec<_>>>()?;
                self.hydrate_historical_fork_credits(tenant_id, &mut cards).await?;
                Ok(cards)
            }

            async fn feed_summary(
                &self,
                tenant_id: &str,
                user_id: &str,
                deck_id: Option<&str>,
            ) -> CoreResult<memoswish_protocol::LearningStats> {
                let mut sql = feed_summary_sql(tenant_id, user_id, deck_id);
                let row = sql.build().fetch_one(&self.pool).await.map_err(crate::feed_candidates::query_error)?;
                let count = |column| -> CoreResult<u32> {
                    u32::try_from(row.try_get::<i64, _>(column).map_err(crate::feed_candidates::query_error)?)
                        .map_err(|_| CoreError::internal("learning count exceeds protocol range"))
                };
                Ok(memoswish_protocol::LearningStats {
                    total_cards: count("total")?,
                    seen_cards: count("seen")?,
                    starred_cards: count("starred")?,
                    total_exposures: u64::try_from(row.try_get::<i64, _>("exposures").map_err(crate::feed_candidates::query_error)?)
                        .map_err(|_| CoreError::internal("invalid exposure total"))?,
                    due_cards: 0,
                    average_retrievability: 0.0
                })
            }

            async fn review_days(
                &self,
                tenant_id: &str,
                user_id: &str,
                deck_id: Option<&str>,
                since: DateTime<Utc>,
                utc_offset_minutes: i32,
            ) -> CoreResult<std::collections::BTreeMap<String, u32>> {
                // 离线事件的曝光时间早于接收时间；手机时钟偏快时用调度记下的校正时间，仍在未来的按接收时间计。
                let mut sql = sqlx::QueryBuilder::<$db>::new("SELECT ");
                review_day_sql(&mut sql, utc_offset_minutes);
                sql.push(" AS day, COUNT(*) AS total FROM feedback_events h WHERE h.rating IS NOT NULL AND h.tenant_id=")
                    .push_bind(tenant_id).push(" AND h.user_id=").push_bind(user_id)
                    .push(" AND h.received_at>=").push_bind(review_since(since));
                if let Some(deck) = deck_id {
                    sql.push(" AND h.card_id IN (SELECT id FROM cards WHERE tenant_id=").push_bind(tenant_id)
                        .push(" AND deck_id=").push_bind(deck).push(")");
                }
                sql.push(" GROUP BY 1");
                let rows = sql.build().fetch_all(&self.pool).await.map_err(crate::feed_candidates::query_error)?;
                rows.iter()
                    .map(|row| {
                        let day = row.try_get::<String, _>("day").map_err(crate::feed_candidates::query_error)?;
                        let total = u32::try_from(row.try_get::<i64, _>("total").map_err(crate::feed_candidates::query_error)?)
                            .map_err(|_| CoreError::internal("review count exceeds protocol range"))?;
                        Ok((day, total))
                    })
                    .collect()
            }

            async fn new_cards_studied(
                &self,
                tenant_id: &str,
                user_id: &str,
                now: DateTime<Utc>,
                utc_offset_minutes: Option<i32>,
            ) -> CoreResult<u32> {
                let query_error = crate::feed_candidates::query_error;
                let offset = match utc_offset_minutes {
                    Some(offset) => i64::from(offset),
                    None => sqlx::query_scalar("SELECT utc_offset_minutes FROM learner_preferences WHERE tenant_id=$1 AND user_id=$2")
                        .bind(tenant_id).bind(user_id).fetch_optional(&self.pool).await.map_err(query_error)?.unwrap_or(0),
                };
                let shift = i32::try_from(offset).map_err(CoreError::internal)? - memoswish_core::learning_controls::DAY_STARTS_AT_MINUTES;
                let shifted = now + chrono::Duration::minutes(shift.into());
                let since = shifted.date_naive().and_time(chrono::NaiveTime::MIN).and_utc() - chrono::Duration::minutes(shift.into());
                // 今天评分的次数不少于总复习次数，说明第一次就在今天；迟到的旧事件有评分但不算复习，要排除。
                let mut sql = sqlx::QueryBuilder::<$db>::new("SELECT COUNT(*) FROM (SELECT h.card_id, COUNT(*) AS ratings FROM feedback_events h WHERE h.rating IS NOT NULL AND COALESCE(CAST(h.application_provenance AS TEXT),'') NOT LIKE '%_not_scheduled%' AND h.tenant_id=");
                sql.push_bind(tenant_id).push(" AND h.user_id=").push_bind(user_id)
                    .push(" AND h.received_at>=").push_bind(review_since(since)).push(" AND ");
                review_day_sql(&mut sql, shift);
                sql.push("=").push_bind(shifted.date_naive().to_string())
                    .push(" GROUP BY h.card_id) today JOIN memory_states m ON m.card_id=today.card_id AND m.tenant_id=").push_bind(tenant_id)
                    .push(" AND m.user_id=").push_bind(user_id).push(" WHERE m.reps>0 AND m.reps<=today.ratings");
                let count: i64 = sql.build_query_scalar().fetch_one(&self.pool).await.map_err(query_error)?;
                u32::try_from(count).map_err(|_| CoreError::internal("learning count exceeds protocol range"))
            }

            async fn desired_retention(&self, tenant_id: &str, user_id: &str) -> CoreResult<Option<f64>> {
                let retention: Option<Option<f64>> =
                    sqlx::query_scalar("SELECT desired_retention FROM learner_preferences WHERE tenant_id=$1 AND user_id=$2")
                        .bind(tenant_id)
                        .bind(user_id)
                        .fetch_optional(&self.pool)
                        .await
                        .map_err(crate::feed_candidates::query_error)?;
                Ok(retention.flatten())
            }

            async fn unanswered_cards(
                &self,
                session: &memoswish_core::repo::FeedSession,
            ) -> CoreResult<std::collections::HashSet<String>> {
                let query_error = crate::feed_candidates::query_error;
                let cards = &session.recent_card_ids;
                if cards.is_empty() {
                    return Ok(Default::default());
                }
                // 卡片编号按发出顺序保存，与末尾的投递位置一一对应。
                let first = session.next_slot.saturating_sub(cards.len() as u64);
                let mut sql = sqlx::QueryBuilder::<$db>::new("SELECT slot,delivery_id FROM feed_deliveries WHERE tenant_id=");
                sql.push_bind(&session.tenant_id).push(" AND user_id=").push_bind(&session.user_id)
                    .push(" AND session_id=").push_bind(&session.id)
                    .push(" AND slot>=").push_bind(i64::try_from(first).map_err(CoreError::internal)?);
                let mut deliveries = std::collections::HashMap::new();
                for row in sql.build().fetch_all(&self.pool).await.map_err(query_error)? {
                    let slot: i64 = row.try_get("slot").map_err(query_error)?;
                    deliveries.insert(slot as u64, row.try_get::<String, _>("delivery_id").map_err(query_error)?);
                }
                let mut sql = sqlx::QueryBuilder::<$db>::new(
                    "SELECT DISTINCT body->>'delivery_id' AS delivery_id FROM feedback_events WHERE body->>'delivery_id' IS NOT NULL AND tenant_id=",
                );
                sql.push_bind(&session.tenant_id).push(" AND user_id=").push_bind(&session.user_id)
                    .push(" AND session_id=").push_bind(&session.id)
                    .push(" AND card_id IN (").push(candidate_ids_sql())
                    .push_bind(serde_json::json!(cards)).push("))");
                let answered = sql.build().fetch_all(&self.pool).await.map_err(query_error)?.iter()
                    .map(|row| row.try_get::<String, _>("delivery_id").map_err(query_error))
                    .collect::<CoreResult<std::collections::HashSet<_>>>()?;
                let latest: std::collections::HashMap<_, _> =
                    cards.iter().zip(first..).collect();
                Ok(latest
                    .into_iter()
                    .filter(|(_, slot)| deliveries.get(slot).is_some_and(|delivery| !answered.contains(delivery)))
                    .map(|(card, _)| card.clone())
                    .collect())
            }

            async fn published_card_counts(
                &self,
                tenant_id: &str,
            ) -> CoreResult<std::collections::HashMap<String, u32>> {
                let mut sql = sqlx::QueryBuilder::<$db>::new(
                    "SELECT deck_id, COUNT(*) AS total FROM cards WHERE publication='published' AND tenant_id=",
                );
                sql.push_bind(tenant_id).push(" GROUP BY deck_id");
                let rows = sql.build().fetch_all(&self.pool).await.map_err(crate::feed_candidates::query_error)?;
                rows.iter()
                    .map(|row| {
                        let deck = row.try_get::<String, _>("deck_id").map_err(crate::feed_candidates::query_error)?;
                        let total = u32::try_from(row.try_get::<i64, _>("total").map_err(crate::feed_candidates::query_error)?)
                            .map_err(|_| CoreError::internal("learning count exceeds protocol range"))?;
                        Ok((deck, total))
                    })
                    .collect()
            }

            async fn starred_feed_cards(
                &self,
                tenant_id: &str,
                user_id: &str,
                deck_id: Option<&str>,
            ) -> CoreResult<Vec<Card>> {
                let mut sql = feed_starred_sql(tenant_id, user_id, deck_id);
                let rows = sql.build().fetch_all(&self.pool).await.map_err(crate::feed_candidates::query_error)?;
                let mut cards = rows.iter().map(|row| {
                    Ok((candidate_last_review(row)?.unwrap_or(DateTime::<Utc>::UNIX_EPOCH), candidate_card(row)?))
                }).collect::<CoreResult<Vec<_>>>()?;
                // 历史 SQLite 文本可有时区与精度差异，统一解析后比较。
                cards.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.created_at.cmp(&b.1.created_at)).then(a.1.id.cmp(&b.1.id)));
                Ok(cards.into_iter().map(|(_, card)| card).collect())
            }
        }
    };
}
