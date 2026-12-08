//! 双库共用最终匹配、排序与证据。数据库索引只提供候选。
use memoswish_core::{CoreError, CoreResult};
use memoswish_protocol::{PublicBlock, PublicCardSnapshot, PublicCatalogMatch, PublicDeckSnapshot};

pub(super) struct SearchTerm {
    pub phrase: String,
    pub anchor: String,
}

impl SearchTerm {
    pub fn parse(raw: Option<&str>) -> CoreResult<Self> {
        let invalid = || CoreError::invalid("community search requires 1 to 120 characters without control characters");
        let raw = raw.ok_or_else(invalid)?;
        if raw.chars().count() > 120 || raw.chars().any(char::is_control) {
            return Err(invalid());
        }
        let phrase = one_line(raw).to_ascii_lowercase();
        let anchor = phrase.split_whitespace().max_by_key(|word| word.chars().count()).ok_or_else(invalid)?;
        // 候选来自规范 JSON 文本，保留引号和反斜杠的 JSON 转义。
        let json = serde_json::to_string(anchor).map_err(CoreError::internal)?;
        Ok(Self { anchor: json[1..json.len() - 1].to_owned(), phrase })
    }

    fn find(&self, text: &str) -> Option<usize> {
        let ascii_word = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
        let word_start = self.phrase.starts_with(ascii_word);
        let word_end = self.phrase.ends_with(ascii_word);
        text.to_ascii_lowercase().match_indices(&self.phrase).find_map(|(start, found)| {
            let end = start + found.len();
            let left = !word_start || !text[..start].ends_with(ascii_word);
            let right = !word_end || !text[end..].starts_with(ascii_word);
            (left && right).then_some(start)
        })
    }

    pub fn evidence(&self, deck: &PublicDeckSnapshot) -> Option<(Relevance, PublicCatalogMatch)> {
        let title = self.find(&one_line(&deck.title)).is_some();
        let tags = deck.tags.iter().any(|tag| self.find(&one_line(tag)).is_some());
        let description = self.find(&one_line(&deck.description)).is_some();
        let metadata = u8::from(title) * 4 + u8::from(tags) * 2 + u8::from(description);
        let mut direct_cards = 0;
        let mut matching_cards = 0;
        let mut direct = Vec::new();
        let mut prose = Vec::new();
        for card in &deck.cards {
            if let Some((is_direct, snippet)) = self.match_card(card) {
                matching_cards += 1;
                let snippets = if is_direct {
                    direct_cards += 1;
                    &mut direct
                } else {
                    &mut prose
                };
                if snippets.len() < 3 {
                    snippets.push(snippet);
                }
            }
        }
        if matching_cards == 0 && metadata == 0 {
            return None;
        }
        let relevance = Relevance { direct_cards, metadata, matching_cards };
        let snippets = direct.into_iter().chain(prose).take(3).collect();
        Some((relevance, PublicCatalogMatch { matching_card_count: matching_cards, snippets }))
    }

    fn match_card(&self, card: &PublicCardSnapshot) -> Option<(bool, String)> {
        let mut first = None;
        let matched = |source: &str| {
            let text = one_line(source);
            self.find(&text).map(|start| snippet(&text, start))
        };
        for block in card.front.iter().chain(&card.back) {
            let (found, direct) = match block {
                PublicBlock::Text { text, .. } => (matched(text), is_command_tag(text)),
                PublicBlock::Quote { text, .. } => (matched(text), false),
                PublicBlock::Code { source, .. } => (matched(source), true),
                PublicBlock::Math { latex, .. } => (matched(latex), false),
                PublicBlock::List { items, .. } => (items.iter().find_map(|item| matched(item)), false),
                PublicBlock::Table { header, rows } => {
                    (header.iter().chain(rows.iter().flatten()).find_map(|cell| matched(cell)), false)
                }
            };
            if let Some(found) = found {
                if direct {
                    return Some((true, found));
                }
                if first.is_none() {
                    first = Some((false, found));
                }
            }
        }
        first
    }
}

// 快照中的命令标签以单独的 cmd:<命令名> 文本块保存。
pub(super) fn is_command_tag(text: &str) -> bool {
    let Some((prefix, name)) = text.trim().split_once(':') else {
        return false;
    };
    prefix.eq_ignore_ascii_case("cmd")
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+'))
}

// 字段优先级由 Ord 的比较顺序固定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(super) struct Relevance {
    direct_cards: u32,
    metadata: u8,
    matching_cards: u32,
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn snippet(text: &str, start: usize) -> String {
    let begin = text[..start].char_indices().rev().nth(23).map_or(0, |(index, _)| index);
    let mut end = text[begin..].chars().filter(|c| {
        !c.is_control()
            && !matches!(*c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    let mut out = String::new();
    if begin > 0 {
        out.push('…');
    }
    out.extend(end.by_ref().take(118));
    if end.next().is_some() {
        out.push('…');
    }
    out
}
