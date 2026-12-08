//! 词句发音请求不修改卡片或既有旁白。接收后由应用生命周期持有执行权。
use crate::{OperationControl, Services};
use memoswish_core::{
    CoreError, CoreResult, Principal,
    ids::sha256_hex,
    server_speech::{CharacterLimits, SpeechAdmission, SpeechCacheKey, SpeechTarget, missing},
    tts::{TtsEngine, TtsRequest},
};
use memoswish_media::tts::elevenlabs::ElevenLabs;
use memoswish_protocol::{AssetRef, TtsTrack};
use std::sync::Arc;

impl Services {
    async fn pronunciation_key(
        &self,
        engine: &ElevenLabs,
        p: Option<&Principal>,
        target: SpeechTarget,
        generate: bool,
    ) -> CoreResult<SpeechCacheKey> {
        let source =
            self.content.explanation_repository().speakable(p, &target, self.auth.privacy_policy(), generate).await?;
        let ns = engine.request_namespace(&source.language)?;
        Ok(SpeechCacheKey { digest: target.cache_key(p, &ns, &source), target, source })
    }

    pub async fn pronunciation_track(
        &self,
        engine: Arc<ElevenLabs>,
        p: Option<Principal>,
        target: SpeechTarget,
        generate: bool,
        operator_user_ids: &[String],
    ) -> CoreResult<TtsTrack> {
        let key = self.pronunciation_key(&engine, p.as_ref(), target, generate).await?;
        let repo = self.content.explanation_repository();
        let policy = self.auth.privacy_policy();
        if let Some(cached) = repo.cached_pronunciation(p.as_ref(), &key, policy, false).await? {
            return Ok(for_delivery(cached.track, &key.target));
        }
        if !generate {
            return Err(missing());
        }
        let p = p.ok_or_else(|| CoreError::Unauthorized("server speech requires a workspace session".into()))?;
        self.limiter.check(&p.tenant_id, 1.0).await?;
        let policy = policy.clone();
        let operator_user_ids = operator_user_ids.to_vec();
        self.operations
            .spawn(async move {
                let request = TtsRequest {
                    text: key.source.text.clone(),
                    language: engine.language_code(&key.source.language)?,
                    voice: "default".into(),
                    speed: 1.0,
                };
                let provider = engine.prepare_execution(&request).await?;
                let (monthly, per_account_daily) = engine.limits();
                let control = OperationControl::current();
                control.begin_acceptance()?;
                let admission = repo
                    .begin_pronunciation(
                        &p,
                        &key,
                        &policy,
                        CharacterLimits { monthly, per_account_daily },
                        &operator_user_ids,
                    )
                    .await?;
                control.accepted();
                let attempt = match admission {
                    SpeechAdmission::Cached(track) => return Ok(for_delivery(*track, &key.target)),
                    SpeechAdmission::Started(attempt) => attempt,
                };
                let output = provider.await?;
                let digest = sha256_hex(&output.audio);
                let track = TtsTrack {
                    audio: AssetRef {
                        key: format!("{digest}.wav"),
                        url: String::new(),
                        mime: output.mime,
                        bytes: output.audio.len() as u64,
                        sha256: digest,
                    },
                    alignment_quality: output.alignment_quality,
                    audio_kind: output.audio_kind,
                    provenance: None,
                    text: request.text.clone(),
                    language: request.language.clone(),
                    engine: engine.id().into(),
                    voice: request.voice.clone(),
                    duration_ms: output.duration_ms,
                    words: output.words,
                };
                repo.publish_pronunciation(&p, &key, &policy, &attempt, &track, &output.audio).await?;
                Ok(for_delivery(track, &key.target))
            })?
            .await
            .map_err(|_| CoreError::Unavailable("server speech execution interrupted".into()))?
    }

    pub async fn pronunciation_bytes(
        &self,
        engine: &ElevenLabs,
        p: Option<&Principal>,
        target: SpeechTarget,
        clip: &str,
    ) -> CoreResult<Vec<u8>> {
        let key = self.pronunciation_key(engine, p, target, false).await?;
        let receipt = self
            .content
            .explanation_repository()
            .cached_pronunciation(p, &key, self.auth.privacy_policy(), true)
            .await?
            .filter(|receipt| receipt.track.audio.key == clip)
            .ok_or_else(missing)?;
        let audio = receipt.audio.ok_or_else(missing)?;
        if audio.len() as u64 != receipt.track.audio.bytes || sha256_hex(&audio) != receipt.track.audio.sha256 {
            return Err(CoreError::Conflict("server speech audio integrity mismatch".into()));
        }
        Ok(audio)
    }
}

fn for_delivery(mut track: TtsTrack, target: &SpeechTarget) -> TtsTrack {
    track.audio.url = format!("{}/{}", target.path(), track.audio.key);
    track
}
