//! 合成凭据与供应商响应仅在适配器内可见。

use std::{collections::BTreeMap, io::Read, path::PathBuf, time::Duration};

use async_trait::async_trait;
use base64::Engine as _;
use memoswish_core::{
    CoreError, CoreResult,
    ids::sha256_hex,
    tts::{PreparedSpeech, TtsEngine, TtsOutput, TtsRequest, VoiceInfo},
};
use memoswish_protocol::{AlignmentQuality, AudioKind, WordTimestamp};
use reqwest::{
    Url,
    header::{self, HeaderValue},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ElevenLabsConfig {
    pub base_url: String,
    pub api_key_file: Option<PathBuf>,
    pub api_key_env: Option<String>,
    pub model_id: String,
    pub voice_version: Option<String>,
    pub voices: BTreeMap<String, String>,
    pub timeout_secs: u64,
    pub monthly_char_limit: i64,
    pub daily_account_char_limit: i64,
}

impl std::fmt::Debug for ElevenLabsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevenLabsConfig").finish_non_exhaustive()
    }
}

impl Default for ElevenLabsConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.elevenlabs.io".into(),
            api_key_file: None,
            api_key_env: None,
            model_id: "eleven_v4".into(),
            voice_version: None,
            voices: BTreeMap::new(),
            timeout_secs: 15,
            monthly_char_limit: 50_000,
            daily_account_char_limit: 2_000,
        }
    }
}

impl ElevenLabsConfig {
    pub fn validate(&self) -> CoreResult<Url> {
        let invalid = || CoreError::invalid("invalid ElevenLabs speech configuration");
        let id = |value: &str| {
            !value.is_empty()
                && value.len() <= 128
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        };
        let base = Url::parse(&self.base_url).map_err(|_| invalid())?;
        let loopback = matches!(base.host_str(), Some("127.0.0.1" | "[::1]"));
        if !(base.scheme() == "https" || base.scheme() == "http" && loopback)
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || self.api_key_file.is_some() == self.api_key_env.is_some()
            || !id(&self.model_id)
            || self.voice_version.as_deref().is_some_and(|version| !id(version))
            || self.voices.is_empty()
            || self
                .voices
                .iter()
                .any(|(lang, voice)| lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_lowercase()) || !id(voice))
            || !(1..=60).contains(&self.timeout_secs)
            || self.monthly_char_limit < 0
            || self.daily_account_char_limit < 0
        {
            return Err(invalid());
        }
        Ok(base)
    }
}

#[derive(Clone)]
pub struct ElevenLabs {
    cfg: ElevenLabsConfig,
    base: Url,
    key: HeaderValue,
    client: reqwest::Client,
    configuration_identity: String,
}

impl std::fmt::Debug for ElevenLabs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevenLabs").finish_non_exhaustive()
    }
}

impl ElevenLabs {
    pub fn new(cfg: ElevenLabsConfig) -> CoreResult<Self> {
        let base = cfg.validate()?;
        let invalid = || CoreError::invalid("ElevenLabs API secret is missing or invalid");
        let value = match (&cfg.api_key_file, &cfg.api_key_env) {
            (Some(path), None) => {
                let file = std::fs::File::open(path).map_err(|_| invalid())?;
                if !file.metadata().map_err(|_| invalid())?.is_file() {
                    return Err(invalid());
                }
                let mut secret = String::new();
                file.take(4097).read_to_string(&mut secret).map_err(|_| invalid())?;
                secret
            }
            (None, Some(name)) => std::env::var(name).map_err(|_| invalid())?,
            _ => return Err(invalid()),
        };
        if value.len() > 4096 || value.trim().is_empty() {
            return Err(invalid());
        }
        let mut key = HeaderValue::from_str(value.trim()).map_err(|_| invalid())?;
        key.set_sensitive(true);
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(memoswish_core::outbound_tls::client_config())
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()
            .map_err(|_| CoreError::Unavailable("ElevenLabs client unavailable".into()))?;
        let configuration_identity = sha256_hex(
            &serde_json::to_vec(&(
                "elevenlabs",
                base.as_str(),
                &cfg.model_id,
                &cfg.voices,
                &cfg.voice_version,
                "pcm_24000-v1",
            ))
            .map_err(|_| CoreError::internal("invalid speech configuration"))?,
        );
        Ok(Self { cfg, base, key, client, configuration_identity })
    }

    pub fn limits(&self) -> (i64, i64) {
        (self.cfg.monthly_char_limit, self.cfg.daily_account_char_limit)
    }

    pub fn configuration_identity(&self) -> &str {
        &self.configuration_identity
    }

    pub fn language_code(&self, lang: &str) -> CoreResult<String> {
        let lang = lang.split('-').next().unwrap_or_default().to_ascii_lowercase();
        let lang = if lang == "cmn" { "zh".into() } else { lang };
        if self.cfg.voices.contains_key(&lang) { Ok(lang) } else { Err(CoreError::SpeechVoiceUnavailable) }
    }

    pub fn request_namespace(&self, lang: &str) -> CoreResult<String> {
        let lang = self.language_code(lang)?;
        let namespace = sha256_hex(
            &serde_json::to_vec(&(
                self.id(),
                self.base.as_str(),
                &self.cfg.model_id,
                &self.cfg.voices[&lang],
                &lang,
                "pcm_24000-v1",
            ))
            .map_err(|_| CoreError::internal("invalid speech configuration"))?,
        );
        // 未设置版本时沿用现有合成缓存键。
        Ok(match &self.cfg.voice_version {
            Some(version) => sha256_hex(format!("{namespace}\0{version}").as_bytes()),
            None => namespace,
        })
    }

    async fn execute(
        &self,
        req: &TtsRequest,
        lang: String,
        permit: tokio::sync::SemaphorePermit<'static>,
    ) -> CoreResult<TtsOutput> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| CoreError::invalid("invalid ElevenLabs endpoint"))?
            .pop_if_empty()
            .extend(["v1", "text-to-speech", self.cfg.voices[&lang].as_str(), "with-timestamps"]);
        url.query_pairs_mut().append_pair("output_format", "pcm_24000");
        let mut payload = serde_json::json!({
            "text": req.text,
            "model_id": self.cfg.model_id,
            "language_code": lang,
        });
        if matches!(self.cfg.model_id.as_str(), "eleven_multilingual_v2" | "eleven_flash_v2_5") {
            payload["voice_settings"] = serde_json::json!({"speed": req.speed});
        }
        let mut response = self
            .client
            .post(url)
            .header("xi-api-key", self.key.clone())
            .header(header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(transport)?;
        if !response.status().is_success() {
            return Err(CoreError::Unavailable("ElevenLabs synthesis failed".into()));
        }
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(CoreError::Unavailable("unexpected ElevenLabs response content type".into()));
        }
        let limit = super::SPEECH_JSON_BYTES;
        if response.content_length().is_some_and(|length| length > limit as u64) {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if chunk.len() > limit - body.len() {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        let text = req.text.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            memoswish_content::processing::WorkBudget::default().scope(|| decode(&body, &text))
        })
        .await
        .map_err(|_| CoreError::Unavailable("ElevenLabs decoder interrupted".into()))?
    }
}

fn transport(error: reqwest::Error) -> CoreError {
    CoreError::Unavailable(if error.is_timeout() {
        "ElevenLabs request timed out".into()
    } else {
        "ElevenLabs transport failed".into()
    })
}

fn too_large() -> CoreError {
    CoreError::Unavailable("ElevenLabs response exceeds size limit".into())
}

#[async_trait]
impl TtsEngine for ElevenLabs {
    fn id(&self) -> &str {
        "elevenlabs"
    }

    fn external_transfer(&self) -> bool {
        true
    }

    fn cost_per_char(&self) -> u32 {
        1
    }

    fn voices(&self) -> Vec<VoiceInfo> {
        self.cfg
            .voices
            .keys()
            .map(|language| VoiceInfo {
                id: "default".into(),
                language: language.clone(),
                description: "Configured ElevenLabs voice".into(),
            })
            .collect()
    }

    async fn synthesize(&self, req: &TtsRequest) -> CoreResult<TtsOutput> {
        self.prepare_execution(req).await?.await
    }

    async fn prepare_execution<'a>(&'a self, req: &'a TtsRequest) -> CoreResult<PreparedSpeech<'a>> {
        req.validate()?;
        let lang = self.language_code(&req.language)?;
        let permit = super::EXECUTIONS
            .try_acquire()
            .map_err(|_| CoreError::Unavailable("speech execution capacity exhausted".into()))?;
        Ok(Box::pin(self.execute(req, lang, permit)))
    }
}

#[derive(Deserialize)]
struct Response {
    audio_base64: String,
    alignment: Option<CharacterAlignment>,
}

#[derive(Deserialize)]
struct CharacterAlignment {
    characters: Vec<String>,
    character_start_times_seconds: Vec<f64>,
    character_end_times_seconds: Vec<f64>,
}

impl CharacterAlignment {
    fn words(self, text: &str, duration: u32) -> Option<Vec<WordTimestamp>> {
        let count = text.chars().count();
        if self.characters.len() != count
            || self.character_start_times_seconds.len() != count
            || self.character_end_times_seconds.len() != count
            || !text.chars().zip(&self.characters).all(|(c, s)| s.chars().eq([c]))
        {
            return None;
        }
        let mut last = 0.0;
        for (&start, &end) in self.character_start_times_seconds.iter().zip(&self.character_end_times_seconds) {
            if !start.is_finite()
                || !end.is_finite()
                || start < last
                || end < start
                || end * 1000.0 > f64::from(duration) + 1.0
            {
                return None;
            }
            last = end;
        }
        Some(
            crate::segment::tokenize(text)
                .into_iter()
                .map(|token| {
                    let start = self.character_start_times_seconds[token.char_start as usize];
                    let end = self.character_end_times_seconds[token.char_end as usize - 1];
                    WordTimestamp {
                        text: token.text,
                        start_ms: ((start * 1000.0).round() as u32).min(duration),
                        end_ms: ((end * 1000.0).round() as u32).min(duration),
                        char_start: token.char_start,
                        char_end: token.char_end,
                    }
                })
                .collect(),
        )
    }
}

fn decode(body: &[u8], text: &str) -> CoreResult<TtsOutput> {
    let response: Response = serde_json::from_reader(memoswish_content::processing::BudgetReader {
        reader: std::io::Cursor::new(body),
        budget: memoswish_content::processing::WorkBudget::default(),
    })
    .map_err(|_| CoreError::invalid("invalid ElevenLabs response"))?;
    if response.audio_base64.len() > super::AUDIO_BYTES.div_ceil(3) * 4 {
        return Err(too_large());
    }
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(response.audio_base64)
        .map_err(|_| CoreError::invalid("invalid ElevenLabs audio encoding"))?;
    let audio = crate::wav::wrap_pcm16_mono(&pcm, 24_000)?;
    let duration_ms =
        crate::wav::wav_duration_ms(&audio).ok_or_else(|| CoreError::invalid("invalid ElevenLabs audio duration"))?;
    let (words, alignment_quality) = response.alignment.and_then(|a| a.words(text, duration_ms)).map_or_else(
        || (super::estimate_word_timestamps(text, duration_ms), AlignmentQuality::Estimated),
        |words| (words, AlignmentQuality::Native),
    );
    super::validate_timestamps(text, &words, duration_ms)?;
    Ok(TtsOutput {
        audio,
        mime: "audio/wav".into(),
        extension: "wav".into(),
        duration_ms,
        words,
        alignment_quality: Some(alignment_quality),
        audio_kind: Some(AudioKind::Speech),
        provenance: None,
    })
}

#[cfg(test)]
mod tests;
