//! 词句语音只接受卡片定位和原文摘要，原文从已获授权的卡片读取。

use crate::{CoreError, CoreResult, Principal, ids::sha256_hex};
use async_trait::async_trait;
use memoswish_protocol::{Card, ContentBlock, PrivacyPolicy, PublicBlock, PublicCardSnapshot, TtsTrack};

pub const CAPABILITY: &str = "server-pronunciation-v1";
pub const CONFIG_CAPABILITY_PREFIX: &str = "server-pronunciation-config-v1:";
pub const CONFIG_HEADER: &str = "x-memoswish-speech-config";

#[derive(Clone, Debug)]
pub enum SpeechCard {
    Workspace { id: String, revision: u32 },
    Published { id: String, version: u32, index: u32 },
}

#[derive(Clone, Debug)]
pub struct SpeechTarget {
    pub card: SpeechCard,
    pub block: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Speakable {
    pub text: String,
    pub language: String,
}

pub fn missing() -> CoreError {
    CoreError::NotFound("speakable card block or cached audio".into())
}

impl SpeechTarget {
    pub fn validate(&self) -> CoreResult<()> {
        let id = match &self.card {
            SpeechCard::Workspace { id, revision } if *revision > 0 => id,
            SpeechCard::Published { id, version, .. } if *version > 0 => id,
            _ => return Err(missing()),
        };
        crate::assets::validate_asset_id(id)?;
        if self.block.len() != 64 || !self.block.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(missing());
        }
        Ok(())
    }

    fn block(&self, lang: Option<&str>, raw: &str, markdown: bool) -> Option<Speakable> {
        let language = lang?;
        if sha256_hex(format!("{language}\0{raw}").as_bytes()) != self.block {
            return None;
        }
        let text = if markdown { crate::tts::strip_markdown(raw) } else { raw.trim().to_owned() };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then(|| Speakable { text, language: language.to_owned() })
    }

    pub fn workspace_block(&self, card: &Card) -> CoreResult<Speakable> {
        if !matches!(&self.card, SpeechCard::Workspace { revision, .. } if *revision == card.revision) {
            return Err(missing());
        }
        for face in [&card.front, &card.back] {
            if let Some(block) = self.block(face.title_lang.as_deref(), &face.title, false) {
                return Ok(block);
            }
            for block in &face.blocks {
                match block {
                    ContentBlock::Text { text, lang, .. } | ContentBlock::Quote { text, lang, .. } => {
                        if let Some(block) = self.block(lang.as_deref(), text, true) {
                            return Ok(block);
                        }
                    }
                    _ => {}
                }
            }
        }
        Err(missing())
    }

    pub fn published_block(&self, card: &PublicCardSnapshot) -> CoreResult<Speakable> {
        card.front
            .iter()
            .chain(&card.back)
            .find_map(|block| match block {
                PublicBlock::Text { text, lang, title_lang, .. } => {
                    self.block(title_lang.as_deref().or(lang.as_deref()), text, false)
                }
                PublicBlock::Quote { text, lang, .. } => self.block(lang.as_deref(), text, true),
                _ => None,
            })
            .ok_or_else(missing)
    }

    pub fn path(&self) -> String {
        let block = &self.block;
        match &self.card {
            SpeechCard::Workspace { id, revision } => format!("/v1/cards/{id}/pronunciation/{revision}/{block}"),
            SpeechCard::Published { id, version, index } => {
                format!("/v1/community/decks/{id}/versions/{version}/cards/{index}/pronunciation/{block}")
            }
        }
    }

    pub fn cache_key(&self, principal: Option<&Principal>, ns: &str, source: &Speakable) -> String {
        let private = match &self.card {
            SpeechCard::Workspace { id, revision } => principal.map(|p| (&p.tenant_id, id, revision)),
            SpeechCard::Published { .. } => None,
        };
        sha256_hex(&serde_json::to_vec(&(private, ns, &source.text)).expect("string tuple serializes"))
    }
}

pub struct SpeechReceipt {
    pub track: TtsTrack,
    pub audio: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct SpeechCacheKey {
    pub target: SpeechTarget,
    pub source: Speakable,
    pub digest: String,
}

#[derive(Clone, Copy)]
pub struct CharacterLimits {
    pub monthly: i64,
    pub per_account_daily: i64,
}

pub enum SpeechAdmission {
    Cached(Box<TtsTrack>),
    Started(SpeechAttempt),
}

pub struct SpeechAttempt {
    pub tenant_id: String,
    pub privacy_revision: i64,
    pub token: String,
}

#[async_trait]
pub trait ServerSpeechRepo: Send + Sync {
    async fn speakable(
        &self,
        p: Option<&Principal>,
        target: &SpeechTarget,
        policy: &PrivacyPolicy,
        generate: bool,
    ) -> CoreResult<Speakable>;

    async fn cached_pronunciation(
        &self,
        p: Option<&Principal>,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        audio: bool,
    ) -> CoreResult<Option<SpeechReceipt>>;

    async fn begin_pronunciation(
        &self,
        p: &Principal,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        limits: CharacterLimits,
        operator_user_ids: &[String],
    ) -> CoreResult<SpeechAdmission>;

    async fn publish_pronunciation(
        &self,
        p: &Principal,
        key: &SpeechCacheKey,
        policy: &PrivacyPolicy,
        admission: &SpeechAttempt,
        track: &TtsTrack,
        audio: &[u8],
    ) -> CoreResult<()>;
}
