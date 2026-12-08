// 临界区沿用隐私注册锁及内容父锁。供应商调用在事务外执行。
use super::*;
use memoswish_core::server_speech::{
    CharacterLimits, ServerSpeechRepo, Speakable, SpeechAdmission, SpeechAttempt, SpeechCacheKey, SpeechCard,
    SpeechReceipt, SpeechTarget, missing as speech_missing,
};

fn speech_db(error: sqlx::Error) -> CoreError {
    tracing::debug!(target: "memoswish::server_pronunciation", code = ?error.as_database_error().and_then(|e| e.code()), "Pronunciation persistence failed");
    db(error)
}

impl Repo {
    async fn pronunciation_publisher(
        tx: &mut Tx<'_>,
        target: &SpeechTarget,
        operator_user_ids: &[String],
    ) -> CoreResult<String> {
        let SpeechCard::Published { id, version, .. } = &target.card else {
            return Err(speech_missing());
        };
        // 现有发布确认绑定提案人。只接受运营账户确认的具体版次，排除普通作者自行确认和种子数据。
        let receipt = if <Db as sqlx::Database>::NAME == "PostgreSQL" {
            "CAST(p.receipt_json AS JSONB)"
        } else {
            "p.receipt_json"
        };
        let sql = format!(
            "SELECT s.tenant_id,p.user_id FROM community_source_decks s
             JOIN community_proposals p ON p.tenant_id=s.tenant_id AND p.status='approved'
             WHERE s.public_deck_id=$1 AND {receipt}->>'public_deck_id'=$1
             AND CAST({receipt}->>'public_version' AS TEXT)=$2"
        );
        let approved: Option<(String, String)> = sqlx::query_as(&sql)
            .bind(id)
            .bind(version.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(speech_db)?;
        approved
            .filter(|(_, user_id)| operator_user_ids.contains(user_id))
            .map(|(tenant, _)| tenant)
            .ok_or_else(speech_missing)
    }

    async fn pronunciation_table_exists(tx: &mut Tx<'_>) -> CoreResult<bool> {
        // 迁移夹具也会删除尚未引入语音表的历史卡片。
        let sql = if <Db as sqlx::Database>::NAME == "PostgreSQL" {
            "SELECT to_regclass('tts_syntheses') IS NOT NULL"
        } else {
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tts_syntheses')"
        };
        sqlx::query_scalar(sql).fetch_one(&mut **tx).await.map_err(speech_db)
    }

    // 删除卡片清空缓存内容，最小尝试和计量记录仍用于费用核对。
    pub(crate) async fn forget_pronunciation_card(tx: &mut Tx<'_>, tenant: &str, card: &str) -> CoreResult<()> {
        if !Self::pronunciation_table_exists(tx).await? {
            return Ok(());
        }
        let work = serde_json::json!({"pronunciation_card": card}).to_string();
        sqlx::query("UPDATE tts_syntheses SET audio=NULL,metadata=NULL,work='{}' WHERE tenant_id=$1 AND work=$2
            AND EXISTS (SELECT 1 FROM background_jobs j WHERE j.tenant_id=$1 AND j.id=tts_syntheses.id AND j.kind='server_pronunciation')")
            .bind(tenant).bind(work).execute(&mut **tx).await.map_err(speech_db)?;
        Ok(())
    }

    pub(crate) async fn forget_pronunciation_deck(tx: &mut Tx<'_>, tenant: &str, deck: &str) -> CoreResult<()> {
        if !Self::pronunciation_table_exists(tx).await? {
            return Ok(());
        }
        let card = if <Db as sqlx::Database>::NAME == "PostgreSQL" {
            "(CAST(tts_syntheses.work AS JSONB)->>'pronunciation_card')"
        } else {
            "json_extract(tts_syntheses.work,'$.pronunciation_card')"
        };
        let sql = format!("UPDATE tts_syntheses SET audio=NULL,metadata=NULL,work='{{}}' WHERE tenant_id=$1
            AND EXISTS (SELECT 1 FROM background_jobs j WHERE j.tenant_id=$1 AND j.id=tts_syntheses.id AND j.kind='server_pronunciation')
            AND {card} IN (SELECT id FROM cards WHERE tenant_id=$1 AND deck_id=$2)");
        sqlx::query(&sql).bind(tenant).bind(deck).execute(&mut **tx).await.map_err(speech_db)?;
        Ok(())
    }

    async fn pronunciation_source_tx(
        tx: &mut Tx<'_>,
        p: Option<&Principal>,
        target: &SpeechTarget,
        policy: &PrivacyPolicy,
    ) -> CoreResult<(Speakable, Option<i64>)> {
        target.validate()?;
        let authorization = if let Some(p) = p {
            p.require(Permission::ContentRead)?;
            Self::lifecycle_lock_tenants(tx, std::slice::from_ref(&p.tenant_id)).await?;
            let role = Self::lifecycle_authorize(tx, p).await?;
            if !role.allows(Permission::ContentRead) {
                return Err(speech_missing());
            }
            Self::privacy_policy_tx(tx, policy).await?;
            let privacy = Self::privacy_read_tx(tx, &p.tenant_id, &p.user_id).await?;
            memoswish_core::privacy::require_purpose(&privacy, policy, "external_tts")?;
            Some((role, privacy.revision))
        } else {
            None
        };
        let text = match &target.card {
            SpeechCard::Workspace { id, .. } => {
                let (Some(p), Some((role, _))) = (p, authorization) else {
                    return Err(speech_missing());
                };
                let card: Json<Card> = sqlx::query_scalar("SELECT body FROM cards WHERE tenant_id=$1 AND id=$2")
                    .bind(&p.tenant_id)
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(speech_db)?
                    .ok_or_else(speech_missing)?;
                if !role.allows(Permission::ContentWrite) && !memoswish_core::content_lifecycle::published(&card.0) {
                    return Err(speech_missing());
                }
                target.workspace_block(&card.0)?
            }
            SpeechCard::Published { id, version, index } => {
                let viewer = p.map_or(CatalogViewer::Anonymous, |p| CatalogViewer::Account { user_id: &p.user_id });
                let detail = Self::visible_detail(tx, viewer, id, Some(*version)).await?.ok_or_else(speech_missing)?;
                let card = detail.snapshot.cards.get(*index as usize).ok_or_else(speech_missing)?;
                target.published_block(card)?
            }
        };
        Ok((text, authorization.map(|(_, revision)| revision)))
    }

    async fn pronunciation_revision(
        tx: &mut Tx<'_>,
        p: Option<&Principal>,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
    ) -> CoreResult<Option<i64>> {
        let (current, revision) = Self::pronunciation_source_tx(tx, p, &key.target, policy).await?;
        if current != key.source {
            return Err(speech_missing());
        }
        Ok(revision)
    }

    async fn pronunciation_cache_tx(
        tx: &mut Tx<'_>,
        key: &SpeechCacheKey,
        audio: bool,
    ) -> CoreResult<Option<SpeechReceipt>> {
        let row = sqlx::query(
            "SELECT s.metadata AS track, CASE WHEN $2=1 THEN s.audio ELSE NULL END AS audio
            FROM background_jobs j JOIN tts_syntheses s ON s.tenant_id=j.tenant_id AND s.id=j.id
            WHERE j.id=$1 AND j.kind='server_pronunciation' AND j.state='succeeded' AND s.metadata IS NOT NULL",
        )
        .bind(&key.digest)
        .bind(i64::from(audio))
        .fetch_optional(&mut **tx)
        .await
        .map_err(speech_db)?;
        let Some(row) = row else { return Ok(None) };
        let Some(track) = row.try_get::<Option<String>, _>("track").map_err(speech_db)? else {
            return Ok(None);
        };
        Ok(Some(SpeechReceipt {
            track: serde_json::from_str(&track).map_err(|_| CoreError::internal("invalid cached pronunciation"))?,
            audio: row.try_get("audio").map_err(speech_db)?,
        }))
    }
}

#[async_trait]
impl ServerSpeechRepo for Repo {
    async fn speakable(
        &self,
        p: Option<&Principal>,
        target: &SpeechTarget,
        policy: &PrivacyPolicy,
        generate: bool,
    ) -> CoreResult<Speakable> {
        let mut tx = self.pool().begin().await.map_err(speech_db)?;
        Self::session_lock(&mut tx).await?;
        if let (true, Some(p)) = (generate, p) {
            Self::check_account_ban(&mut tx, &p.user_id).await?;
        }
        let (source, _) = Self::pronunciation_source_tx(&mut tx, p, target, policy).await?;
        tx.commit().await.map_err(speech_db)?;
        Ok(source)
    }

    async fn cached_pronunciation(
        &self,
        p: Option<&Principal>,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        audio: bool,
    ) -> CoreResult<Option<SpeechReceipt>> {
        let mut tx = self.pool().begin().await.map_err(speech_db)?;
        Self::session_lock(&mut tx).await?;
        Self::pronunciation_revision(&mut tx, p, key, policy).await?;
        let receipt = Self::pronunciation_cache_tx(&mut tx, key, audio).await?;
        tx.commit().await.map_err(speech_db)?;
        Ok(receipt)
    }

    async fn begin_pronunciation(
        &self,
        p: &Principal,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        limits: CharacterLimits,
        operator_user_ids: &[String],
    ) -> CoreResult<SpeechAdmission> {
        let mut tx = self.pool().begin().await.map_err(speech_db)?;
        Self::session_lock(&mut tx).await?;
        Self::check_account_ban(&mut tx, &p.user_id).await?;
        let privacy_revision =
            Self::pronunciation_revision(&mut tx, Some(p), key, policy).await?.ok_or_else(speech_missing)?;
        if let Some(receipt) = Self::pronunciation_cache_tx(&mut tx, key, false).await? {
            tx.commit().await.map_err(speech_db)?;
            return Ok(SpeechAdmission::Cached(Box::new(receipt.track)));
        }
        let tenant_id = Self::pronunciation_publisher(&mut tx, &key.target, operator_user_ids).await?;
        let prior: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM background_jobs WHERE id=$1 AND kind='server_pronunciation'")
                .bind(&key.digest)
                .fetch_one(&mut *tx)
                .await
                .map_err(speech_db)?;
        if prior != 0 {
            return Err(CoreError::Unavailable("server speech attempt is pending or unresolved".into()));
        }
        let token = new_id();
        let now = Self::asset_now(&mut tx).await?;
        let time =
            chrono::DateTime::from_timestamp_millis(now).ok_or_else(|| CoreError::internal("invalid database time"))?;
        let day = time.format("%Y-%m-%d").to_string();
        let month = time.format("%Y-%m").to_string();
        let account = sha256_hex(format!("{day}\0{}", p.user_id).as_bytes());
        let amount = key.source.text.chars().count() as i64;
        let metric = format!("server_pronunciation_chars:{account}");
        let (monthly, daily): (i64, i64) = sqlx::query_as(
            "SELECT CAST(COALESCE(SUM(amount),0) AS BIGINT),
                    CAST(COALESCE(SUM(CASE WHEN metric=$3 AND period=$4 THEN amount ELSE 0 END),0) AS BIGINT)
             FROM quota_operations
             WHERE period >= $1 AND period <= $2 AND metric LIKE 'server_pronunciation_chars:%'
               AND state IN ('reserved','committed')",
        )
        .bind(format!("{month}-01"))
        .bind(format!("{month}-31"))
        .bind(&metric)
        .bind(&day)
        .fetch_one(&mut *tx)
        .await
        .map_err(speech_db)?;
        if amount > limits.monthly.saturating_sub(monthly) {
            return Err(CoreError::SpeechMonthlyCap);
        }
        if amount > limits.per_account_daily.saturating_sub(daily) {
            return Err(CoreError::SpeechDailyCap);
        }
        // 缓存归发布工作区，读者删除自己的工作区时保留该缓存。
        // 终态 job 只证明一次性发送准入成功。供应商结果由 attempt 及缓存记录证明。
        sqlx::query(
            "INSERT INTO background_jobs(tenant_id,id,kind,idempotency_key,payload,state,attempts,max_attempts,
            available_at_ms,enqueued_at_ms) VALUES($1,$2,'server_pronunciation',$2,'{}','succeeded',1,1,$3,$3)",
        )
        .bind(&tenant_id)
        .bind(&key.digest)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(speech_db)?;
        sqlx::query("INSERT INTO tts_syntheses(tenant_id,id,work) VALUES($1,$2,'{}')")
            .bind(&tenant_id)
            .bind(&key.digest)
            .execute(&mut *tx)
            .await
            .map_err(speech_db)?;
        sqlx::query("INSERT INTO tts_provider_attempts(tenant_id,synthesis_id,claim_token,outcome) VALUES($1,$2,$3,'uncertain')")
            .bind(&tenant_id).bind(&key.digest).bind(&token).execute(&mut *tx).await.map_err(speech_db)?;
        sqlx::query(
            "INSERT INTO quota_operations(tenant_id,operation_id,metric,period,amount,state)
            VALUES($1,$2,$3,$4,$5,'reserved')",
        )
        .bind(&tenant_id)
        .bind(&key.digest)
        .bind(metric)
        .bind(day)
        .bind(amount)
        .execute(&mut *tx)
        .await
        .map_err(speech_db)?;
        // 此提交保留可能已发生的费用，重启和未知结果都不能获得第二次调用权。
        tx.commit().await.map_err(speech_db)?;
        Ok(SpeechAdmission::Started(SpeechAttempt { tenant_id, privacy_revision, token }))
    }

    async fn publish_pronunciation(
        &self,
        p: &Principal,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        admission: &SpeechAttempt,
        track: &TtsTrack,
        audio: &[u8],
    ) -> CoreResult<()> {
        let mut tx = self.pool().begin().await.map_err(speech_db)?;
        Self::session_lock(&mut tx).await?;
        if Self::pronunciation_revision(&mut tx, Some(p), key, policy).await? != Some(admission.privacy_revision) {
            return Err(CoreError::Forbidden("privacy changed after synthesis admission".into()));
        }
        let changed = sqlx::query(
            "UPDATE tts_provider_attempts SET outcome='returned'
            WHERE tenant_id=$1 AND synthesis_id=$2 AND claim_token=$3 AND outcome='uncertain'
            AND EXISTS (SELECT 1 FROM background_jobs j WHERE j.tenant_id=$1 AND j.id=$2
                        AND j.kind='server_pronunciation' AND j.state='succeeded')",
        )
        .bind(&admission.tenant_id)
        .bind(&key.digest)
        .bind(&admission.token)
        .execute(&mut *tx)
        .await
        .map_err(speech_db)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict("server speech publication changed".into()));
        }
        let settled = sqlx::query(
            "UPDATE quota_operations SET state='committed'
            WHERE tenant_id=$1 AND operation_id=$2 AND state='reserved' AND metric LIKE 'server_pronunciation_chars:%'",
        )
        .bind(&admission.tenant_id)
        .bind(&key.digest)
        .execute(&mut *tx)
        .await
        .map_err(speech_db)?;
        if settled.rows_affected() != 1 {
            return Err(CoreError::Conflict("server speech reservation is missing".into()));
        }
        sqlx::query("UPDATE tts_syntheses SET metadata=$3,audio=$4 WHERE tenant_id=$1 AND id=$2")
            .bind(&admission.tenant_id)
            .bind(&key.digest)
            .bind(json(track)?)
            .bind(audio)
            .execute(&mut *tx)
            .await
            .map_err(speech_db)?;
        tx.commit().await.map_err(speech_db)?;
        Ok(())
    }
}
