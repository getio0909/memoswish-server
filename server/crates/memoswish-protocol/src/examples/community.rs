use super::*;

pub(super) fn fixtures() -> Vec<(&'static str, serde_json::Value)> {
    let public_deck_id = "public-deck-7".to_owned();
    let author = PublicAuthor { public_author_id: "author-8c9".into(), pseudonym: "Paper Kite".into() };
    let snapshot = PublicDeckSnapshot {
        title: "Squares".into(),
        description: "A short geometry lesson".into(),
        tags: vec!["geometry".into()],
        language: "en".into(),
        difficulty: Some("introductory".into()),
        bgm_preset_id: Some(CommunityBgmPreset::BgmCalmPad),
        cards: vec![PublicCardSnapshot {
            front: vec![
                PublicBlock::Text {
                    text: "How do we find the area?".into(),
                    lang: None,
                    title_lang: Some("en-US".into()),
                    pronunciation_audio: None,
                },
                PublicBlock::Math { latex: "s^2".into(), display: true },
            ],
            back: vec![
                PublicBlock::Code { language: "text".into(), source: "s * s".into(), highlight_lines: vec![1] },
                PublicBlock::Quote {
                    text: "Multiply side by side.".into(),
                    source: Some("Lesson notes".into()),
                    lang: Some("en-US".into()),
                    pronunciation_audio: None,
                },
                PublicBlock::List { items: vec!["Measure a side".into(), "Square it".into()], ordered: true },
                PublicBlock::Table {
                    header: vec!["Side".into(), "Area".into()],
                    rows: vec![vec!["3".into(), "9".into()]],
                },
            ],
        }],
        attribution: PublicAttribution {
            author: author.clone(),
            license: CommunityLicense::CcBySa40,
            credits: "Paper Kite".into(),
            sources: vec!["Original lesson".into()],
            rights_statement: "Original text and examples".into(),
            modification_note: "Added a table".into(),
            source_url: None,
        },
    };
    let target = PublicationTarget::Update { public_deck_id: public_deck_id.clone(), expected_version: 1 };
    let summary = PublicDeckSummary {
        public_deck_id: public_deck_id.clone(),
        public_version: 2,
        title: snapshot.title.clone(),
        description: snapshot.description.clone(),
        tags: snapshot.tags.clone(),
        language: snapshot.language.clone(),
        difficulty: snapshot.difficulty.clone(),
        author: author.clone(),
        card_count: 1,
        added_by_count: 3,
        search_match: None,
    };
    let receipt = CommunityProposalReceipt {
        proposal_id: "proposal-7".into(),
        // 绑定示例账户、工作区、客户端和授权，按规范字节计算摘要。
        snapshot_digest: SnapshotDigest::try_from(
            "4d16b9784ddbfccbebe120a97fe6b4d17bb050a930282a6e5549986a1981b5dc".to_owned(),
        )
        .unwrap(),
        confirmation_url: "https://example.com/community/confirm/proposal-7".into(),
        expires_at: sample_feed_page().generated_at,
    };
    let preview = CommunityPreview {
        public_deck_id: public_deck_id.clone(),
        public_version: 2,
        card_index: 0,
        snapshot: snapshot.clone(),
        delivery_id: (),
    };
    let mut page = sample_feed_page();
    let mut learning = page.items.remove(0);
    learning.community_report_target = Some(CommunityCardTarget {
        public_deck_id: public_deck_id.clone(),
        public_version: 2,
        card_id: CommunityCardTarget::card_id(0),
    });
    page.prefetch.entries.retain(|entry| entry.slot == learning.slot);
    let mut pack = sample_deck_pack();
    pack.community_notice = Some(CommunityDeckNotice {
        origin: CommunityFork { public_deck_id: public_deck_id.clone(), public_version: 2 },
        attribution: PublicAttribution {
            source_url: Some("https://example.com/instance/c/public-deck-7".into()),
            ..snapshot.attribution.clone()
        },
    });
    let v1 = CommunityFork { public_deck_id: public_deck_id.clone(), public_version: 1 };
    let digest = "f70a2030c0d73abfbf68a14eee79234dc213e6d4eed5d187d1cf3ddcbe717bfa";
    pack.cards[0].attributes.insert("community_origin".into(), serde_json::to_value(&v1).unwrap());
    pack.cards[0].attributes.insert("community_attribution".into(), digest.into());
    pack.community_notices.insert(
        digest.into(),
        CommunityAttributionNotice {
            origins: vec![v1],
            attribution: pack.community_notice.as_ref().unwrap().attribution.clone(),
        },
    );
    vec![
        ("deck-pack-community", serde_json::to_value(pack).unwrap()),
        (
            "community-list-query",
            serde_json::to_value(CommunityListQuery { cursor: Some("list-next".into()), limit: Some(10) }).unwrap(),
        ),
        (
            "anonymous-community-feed-query",
            serde_json::to_value(AnonymousCommunityFeedQuery {
                cursor: Some("feed-next".into()),
                limit: Some(20),
                preferred_community_language: Some("en".into()),
            })
            .unwrap(),
        ),
        (
            "community-subscriptions-page",
            serde_json::to_value(CommunitySubscriptionsPage {
                items: vec![CommunitySubscriptionEntry { deck: summary.clone(), has_new_version: true }],
                next_cursor: Some("subscriptions-next".into()),
            })
            .unwrap(),
        ),
        (
            "published-deck",
            serde_json::to_value(PublishedDeck {
                source_deck_id: "0192f3a0-0000-7000-8000-0000000000d1".into(),
                public_deck_id: summary.public_deck_id.clone(),
                public_version: 2,
                title: summary.title.clone(),
                card_count: 12,
                added_by_count: 3,
                published_at: receipt.expires_at,
            })
            .unwrap(),
        ),
        (
            "community-author-profile",
            serde_json::to_value(CommunityAuthorProfile { author: Some(author.clone()) }).unwrap(),
        ),
        (
            "community-author-profile-update",
            serde_json::to_value(CommunityAuthorProfileUpdate { pseudonym: author.pseudonym.clone() }).unwrap(),
        ),
        (
            "community-hidden-decks-page",
            serde_json::to_value(CommunityHiddenDecksPage {
                public_deck_ids: vec![public_deck_id.clone()],
                titles: [(public_deck_id.clone(), snapshot.title.clone())].into(),
                next_cursor: None,
            })
            .unwrap(),
        ),
        (
            "community-blocked-authors-page",
            serde_json::to_value(CommunityBlockedAuthorsPage {
                public_author_ids: vec![author.public_author_id.clone()],
                pseudonyms: [(author.public_author_id.clone(), author.pseudonym.clone())].into(),
                next_cursor: None,
            })
            .unwrap(),
        ),
        ("public-deck-snapshot", serde_json::to_value(snapshot.clone()).unwrap()),
        ("public-deck-snapshot-recorded", {
            let mut recorded = snapshot.clone();
            let mut asset = super::sample_pronunciation_asset();
            asset.key = format!("{}.mp3", asset.sha256);
            asset.url = format!("/v1/community/decks/{}/versions/1/pronunciation/{}", public_deck_id, asset.key);
            if let PublicBlock::Text { pronunciation_audio, .. } = &mut recorded.cards[0].front[0] {
                *pronunciation_audio = Some(asset);
            }
            serde_json::to_value(recorded).unwrap()
        }),
        (
            "public-deck-detail",
            serde_json::to_value(PublicDeckDetail {
                public_deck_id: public_deck_id.clone(),
                public_version: 2,
                added_by_count: 3,
                snapshot: snapshot.clone(),
            })
            .unwrap(),
        ),
        (
            "public-catalog-query",
            serde_json::to_value(PublicCatalogQuery {
                q: Some("area".into()),
                language: Some("en".into()),
                tag: Some("geometry".into()),
                difficulty: Some("introductory".into()),
                sort: Some(CatalogSort::Popular),
                cursor: None,
                limit: Some(5),
            })
            .unwrap(),
        ),
        (
            "public-catalog-page",
            serde_json::to_value(PublicCatalogPage {
                items: vec![PublicDeckSummary {
                    search_match: Some(PublicCatalogMatch {
                        matching_card_count: 1,
                        snippets: vec!["How do we find the area?".into()],
                    }),
                    ..summary
                }],
                next_cursor: Some("catalog-next".into()),
            })
            .unwrap(),
        ),
        (
            "community-proposal-request",
            serde_json::to_value(CommunityProposalRequest {
                target: target.clone(),
                source_deck_id: "source".into(),
                source_deck_revision: 4,
                cards: vec![CommunitySourceCard { card_id: "card".into(), revision: 3, public_tags: vec![] }],
                title: snapshot.title.clone(),
                description: snapshot.description.clone(),
                tags: snapshot.tags.clone(),
                language: snapshot.language.clone(),
                difficulty: snapshot.difficulty.clone(),
                bgm_preset_id: snapshot.bgm_preset_id.clone(),
                pseudonym: author.pseudonym.clone(),
                credits: snapshot.attribution.credits.clone(),
                sources: snapshot.attribution.sources.clone(),
                rights_statement: snapshot.attribution.rights_statement.clone(),
                modification_note: snapshot.attribution.modification_note.clone(),
            })
            .unwrap(),
        ),
        ("community-proposal-receipt", serde_json::to_value(receipt.clone()).unwrap()),
        (
            "community-proposal-preview",
            serde_json::to_value(CommunityProposalPreview {
                receipt: receipt.clone(),
                target: target.into(),
                snapshot: snapshot.clone(),
                omitted_items: vec!["image".into()],
                client_label: Some("Example client".into()),
            })
            .unwrap(),
        ),
        (
            "community-approval",
            serde_json::to_value(CommunityApproval {
                proposal_id: receipt.proposal_id,
                snapshot_digest: receipt.snapshot_digest,
                license: CommunityLicense::CcBySa40,
            })
            .unwrap(),
        ),
        (
            "community-unpublish",
            serde_json::to_value(CommunityUnpublish { public_deck_id: public_deck_id.clone(), expected_version: 2 })
                .unwrap(),
        ),
        (
            "community-fork",
            serde_json::to_value(CommunityFork { public_deck_id: public_deck_id.clone(), public_version: 2 }).unwrap(),
        ),
        (
            "community-fork-receipt",
            serde_json::to_value(CommunityForkReceipt {
                public_deck_id: public_deck_id.clone(),
                public_version: 2,
                deck_id: "copy".into(),
            })
            .unwrap(),
        ),
        (
            "community-fork-update",
            serde_json::to_value(CommunityForkUpdate {
                deck_id: "copy".into(),
                public_deck_id: public_deck_id.clone(),
                public_version: 3,
                preview_token: None,
            })
            .unwrap(),
        ),
        (
            "community-fork-update-receipt",
            serde_json::to_value(CommunityForkUpdateReceipt {
                deck_id: "copy".into(),
                public_deck_id: public_deck_id.clone(),
                public_version: 3,
                updated: 2,
                added: 1,
                archived: 1,
                kept_local: 1,
            })
            .unwrap(),
        ),
        (
            "community-fork-diff-query",
            serde_json::to_value(CommunityForkDiffQuery {
                deck_id: "copy".into(),
                public_deck_id: public_deck_id.clone(),
                public_version: 3,
                cursor: None,
                limit: Some(10),
            })
            .unwrap(),
        ),
        (
            "community-fork-diff",
            serde_json::to_value(CommunityForkDiff {
                from_version: 2,
                preview_token: "a".repeat(64),
                added: 0,
                edited: 1,
                archived: 0,
                kept_local: 0,
                unchanged: 1,
                legacy_untracked: false,
                entries: vec![CommunityDiffEntry {
                    kind: CommunityDiffKind::Edited,
                    title: Some("Search the current directory".into()),
                    changes: vec![CommunityDiffField {
                        field: CommunityDiffFieldName::Back,
                        before: vec![CommunityDiffExcerpt { text: "find .".into(), code: true }],
                        after: vec![CommunityDiffExcerpt { text: "find . -type f".into(), code: true }],
                    }],
                }],
                next_cursor: None,
            })
            .unwrap(),
        ),
        (
            "community-fork-overlap",
            serde_json::to_value(CommunityForkOverlap {
                target_card_count: 2,
                decks: vec![CommunityOverlapDeck {
                    deck_id: "copy".into(),
                    title: "Shell basics".into(),
                    matching_cards: 1,
                    same_lineage: true,
                }],
                scan_limited: false,
                more_matches: false,
            })
            .unwrap(),
        ),
        (
            "community-subscription",
            serde_json::to_value(CommunitySubscription { public_deck_id: public_deck_id.clone(), subscribed: true })
                .unwrap(),
        ),
        (
            "community-report",
            serde_json::to_value(CommunityReport {
                public_deck_id: public_deck_id.clone(),
                public_version: 2,
                reason: "Missing source".into(),
                card_id: None,
                note: None,
            })
            .unwrap(),
        ),
        (
            "community-card-report",
            serde_json::to_value(CommunityReport {
                public_deck_id: public_deck_id.clone(),
                public_version: 2,
                reason: "incorrect_content".into(),
                card_id: Some("card-1".into()),
                note: Some("This command omits the output file.".into()),
            })
            .unwrap(),
        ),
        (
            "community-card-reports-page",
            serde_json::to_value(CommunityCardReportsPage {
                groups: vec![CommunityCardReportGroup {
                    target: CommunityCardTarget {
                        public_deck_id: public_deck_id.clone(),
                        public_version: 2,
                        card_id: "card-1".into(),
                    },
                    snapshot: snapshot.cards[0].clone(),
                    categories: [("incorrect_content".into(), 2)].into(),
                }],
                next_cursor: None,
            })
            .unwrap(),
        ),
        ("community-hide", serde_json::to_value(CommunityHide { public_deck_id, hidden: true }).unwrap()),
        (
            "community-block",
            serde_json::to_value(CommunityBlock { public_author_id: author.public_author_id, blocked: true }).unwrap(),
        ),
        (
            "account-feed-preferences",
            serde_json::to_value(AccountFeedPreferences { only_own_knowledge: false }).unwrap(),
        ),
        (
            "account-feed-preference-update",
            serde_json::to_value(AccountFeedPreferenceUpdate { only_own_knowledge: true }).unwrap(),
        ),
        (
            "mixed-feed-page",
            serde_json::to_value(MixedFeedPage {
                mode: page.mode,
                policy_version: page.policy_version,
                session_id: page.session_id,
                items: vec![
                    MixedFeedItem::Learning(Box::new(learning)),
                    MixedFeedItem::CommunityPreview(Box::new(preview.clone())),
                ],
                next_cursor: "mixed-next".into(),
                prefetch: page.prefetch,
                generated_at: page.generated_at,
            })
            .unwrap(),
        ),
        (
            "anonymous-community-feed",
            serde_json::to_value(AnonymousCommunityFeed {
                items: vec![preview],
                next_cursor: Some("guest-next".into()),
            })
            .unwrap(),
        ),
        (
            "feed-query-community",
            serde_json::to_value(FeedQuery {
                include_community: Some(true),
                preferred_community_language: Some("zh".into()),
                ..Default::default()
            })
            .unwrap(),
        ),
    ]
}
