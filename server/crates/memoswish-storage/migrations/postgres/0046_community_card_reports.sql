-- 保留原举报与擦除入口，-1 表示整组举报，其余为不可变快照的零基卡片位置。
ALTER TABLE community_reports ADD COLUMN card_index BIGINT NOT NULL DEFAULT -1 CHECK (card_index >= -1);
ALTER TABLE community_reports ADD COLUMN resolved_in_version BIGINT
    CHECK (resolved_in_version IS NULL OR (card_index >= 0 AND resolved_in_version > public_version));
ALTER TABLE community_reports DROP CONSTRAINT community_reports_pkey;
ALTER TABLE community_reports ADD PRIMARY KEY (user_id, public_deck_id, public_version, card_index);
ALTER TABLE community_reports DROP CONSTRAINT community_reports_category_check;
ALTER TABLE community_reports ADD CHECK (category IN (
    'copyright', 'privacy', 'abuse', 'spam', 'unsafe', 'other', 'incorrect_content', 'unclear', 'licence_attribution'
));
CREATE INDEX community_reports_open_cards ON community_reports(public_deck_id, public_version, card_index)
    WHERE card_index >= 0 AND resolved_in_version IS NULL;
