-- 已有订阅从升级时可见的版本起算，后续仅在主动复制新版时推进。
ALTER TABLE community_subscriptions ADD COLUMN baseline_version BIGINT NOT NULL DEFAULT 1 CHECK (baseline_version > 0);
UPDATE community_subscriptions SET baseline_version = (
    SELECT current_version FROM community_catalog WHERE community_catalog.public_deck_id = community_subscriptions.public_deck_id
);
