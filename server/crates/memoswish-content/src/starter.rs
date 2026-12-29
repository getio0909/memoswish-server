//! 自有教学内容；选择安装才复制到当前工作区。
use memoswish_protocol::*;

struct Starter {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    /// 正面的语言，也是卡组的语言。
    language: &'static str,
    /// 背面和说明所用的语言，App 据此把看得懂的排在前面。
    explained_in: &'static str,
    tags: &'static [&'static str],
    /// 每行一张卡片，正反面以制表符分隔。
    cards: &'static str,
}

/// 第一套卡组发布后内容固定，不改动已安装者的重试回执。
const LEARNING_BASICS: &str = "learning-basics-v1";

const STARTERS: [Starter; 6] = [
    Starter {
        id: "spanish-first-words-v1",
        title: "First words in Spanish",
        description: "40 words and phrases for your first conversations.",
        language: "es",
        explained_in: "en",
        tags: &["spanish"],
        cards: include_str!("starter/spanish-en.tsv"),
    },
    Starter {
        id: "world-capitals-en-v1",
        title: "Capital cities",
        description: "40 countries and their capitals, including the ones people often mix up.",
        language: "en",
        explained_in: "en",
        tags: &["geography"],
        cards: include_str!("starter/capitals-en.tsv"),
    },
    Starter {
        id: "memory-basics-en-v1",
        title: "How to remember more",
        description: "6 cards on why testing yourself and spreading reviews out works.",
        language: "en",
        explained_in: "en",
        tags: &["learning"],
        cards: include_str!("starter/memory-en.tsv"),
    },
    Starter {
        id: "everyday-english-zh-v1",
        title: "日常英语短句",
        description: "40 句聊天、购物和约时间常用的英语。",
        language: "en",
        explained_in: "zh-CN",
        tags: &["英语"],
        cards: include_str!("starter/english-zh.tsv"),
    },
    Starter {
        id: "world-capitals-zh-v1",
        title: "世界首都",
        description: "40 个国家和它们的首都，包括容易记错的几个。",
        language: "zh-CN",
        explained_in: "zh-CN",
        tags: &["地理"],
        cards: include_str!("starter/capitals-zh.tsv"),
    },
    Starter {
        id: LEARNING_BASICS,
        title: "从三张卡开始",
        description: "主动回忆、间隔复习与小步学习。选择后加入当前工作区。",
        language: "zh-CN",
        explained_in: "zh-CN",
        tags: &["学习方法"],
        cards: include_str!("starter/memory-zh.tsv"),
    },
];

impl Starter {
    fn cards(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.cards.lines().filter_map(|line| line.split_once('\t'))
    }

    fn entry(&self) -> StarterDeck {
        StarterDeck {
            id: self.id.into(),
            title: self.title.into(),
            description: self.description.into(),
            attribution: "Memoswish contributors".into(),
            rights: "Apache-2.0".into(),
            explained_in: Some(self.explained_in.into()),
            card_count: u32::try_from(self.cards().count()).ok(),
        }
    }
}

pub fn catalog() -> Vec<StarterDeck> {
    STARTERS.iter().map(Starter::entry).collect()
}

pub fn pack(id: &str) -> memoswish_core::CoreResult<DeckPack> {
    let starter =
        STARTERS.iter().find(|s| s.id == id).ok_or_else(|| memoswish_core::CoreError::NotFound("starter".into()))?;
    let entry = starter.entry();
    let now = chrono::DateTime::from_timestamp(0, 0).expect("epoch");
    // 第一套已发布安装包的署名参与回执指纹，保持旧版字节。
    let attribution = if starter.id == LEARNING_BASICS { "LearnTok contributors" } else { &entry.attribution };
    let titled = |text: &str, language: &str| CardFace {
        // 正反面语言不同时分别注明，朗读才会用对语言。
        title_lang: (starter.language != starter.explained_in).then(|| language.into()),
        ..CardFace::simple(text, "")
    };
    let cards: Vec<_> = starter
        .cards()
        .enumerate()
        .map(|(i, (front, back))| Card {
            content: Some(ContentMetadata {
                observed_generation: None,
                publication: "published".into(),
                provenance: ContentProvenance {
                    method: "starter".into(),
                    attribution: attribution.into(),
                    rights: entry.rights.clone(),
                    ..Default::default()
                },
            }),
            id: format!("starter-{i}"),
            deck_id: starter.id.into(),
            template: "basic".into(),
            language: starter.language.into(),
            front: titled(front, starter.language),
            back: titled(back, starter.explained_in),
            tags: vec![],
            attributes: Default::default(),
            tts: None,
            bgm: None,
            ducking: Default::default(),
            visual: Default::default(),
            revision: 1,
            created_at: now,
            updated_at: now,
        })
        .collect();
    Ok(DeckPack {
        community_notice: None,
        community_notices: Default::default(),
        version: "1.0".into(),
        deck: Deck {
            revision: Some(1),
            id: starter.id.into(),
            title: starter.title.into(),
            description: starter.description.into(),
            language: starter.language.into(),
            tags: starter.tags.iter().map(|tag| (*tag).into()).collect(),
            card_count: entry.card_count.unwrap_or_default(),
            created_at: now,
        },
        cards,
        exported_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_starter_is_complete_and_has_no_repeated_front() {
        for entry in catalog() {
            let starter = STARTERS.iter().find(|starter| starter.id == entry.id).unwrap();
            let pack = pack(&entry.id).unwrap();
            // 漏掉制表符的行会被跳过，用行数核对。
            assert_eq!(pack.cards.len(), starter.cards.lines().count(), "{}", entry.id);
            assert_eq!(Some(pack.deck.card_count), entry.card_count);
            let fronts: std::collections::HashSet<_> = pack.cards.iter().map(|card| &card.front.title).collect();
            assert_eq!(fronts.len(), pack.cards.len(), "{}", entry.id);
            assert!(pack.cards.iter().all(|card| !card.back.title.trim().is_empty()));
        }
        for language in ["en", "zh-CN"] {
            assert!(catalog().iter().filter(|entry| entry.explained_in.as_deref() == Some(language)).count() >= 3);
        }
        assert!(pack("missing").is_err());
    }
}
