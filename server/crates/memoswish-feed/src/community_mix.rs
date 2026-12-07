//! 公开预览占展示位置，不消耗学习 slot、回执或预取条目。
use memoswish_core::repo::{FeedIssuanceState, FeedSession, IssuedFeed, PreviewRef};
use memoswish_protocol::{FeedPage, MixedFeedItem, MixedFeedPage};

const LEARNING_PER_PREVIEW: usize = 4;

pub(crate) fn plan(
    page: &mut FeedPage,
    state: &FeedIssuanceState,
    successor: &mut FeedSession,
    due_count: usize,
    limit: usize,
    recent_window: usize,
) -> (usize, Vec<(usize, PreviewRef)>) {
    let mut available = state.previews.iter();
    if page.items.is_empty() {
        return (0, available.take(limit).map(|p| (0, p.clone())).collect());
    }
    let mut credit = state.preview_credit;
    let mut consumed = 0;
    let mut previews = Vec::new();
    for _ in 0..limit {
        let next = page.items.get(consumed);
        if credit >= LEARNING_PER_PREVIEW
            && consumed >= due_count
            && let Some(preview) = available.next()
        {
            previews.push((consumed, preview.clone()));
            credit = 0;
        } else if next.is_some() {
            consumed += 1;
            credit = (credit + 1).min(LEARNING_PER_PREVIEW);
        } else {
            break;
        }
    }
    if consumed < page.items.len() {
        page.items.truncate(consumed);
        page.prefetch.entries.truncate(consumed);
        successor.next_slot = state.session.next_slot + consumed as u64;
        successor.recent_card_ids.clone_from(&state.session.recent_card_ids);
        successor.recent_card_ids.extend(page.items.iter().map(|i| i.card.id.clone()));
        let excess = successor.recent_card_ids.len().saturating_sub(recent_window.max(50));
        successor.recent_card_ids.drain(..excess);
    }
    (credit, previews)
}

pub fn mixed_page(issued: IssuedFeed) -> MixedFeedPage {
    let page = issued.learning;
    let mut previews = issued.previews.into_iter().peekable();
    let mut items = Vec::with_capacity(page.items.len() + previews.len());
    for (index, learning) in page.items.into_iter().map(Some).chain([None]).enumerate() {
        while let Some((_, preview)) = previews.next_if(|(after, _)| *after == index) {
            items.push(MixedFeedItem::CommunityPreview(Box::new(preview)));
        }
        if let Some(learning) = learning {
            items.push(MixedFeedItem::Learning(Box::new(learning)));
        }
    }
    MixedFeedPage {
        items,
        mode: page.mode,
        policy_version: page.policy_version,
        session_id: page.session_id,
        next_cursor: page.next_cursor,
        prefetch: page.prefetch,
        generated_at: page.generated_at,
    }
}
