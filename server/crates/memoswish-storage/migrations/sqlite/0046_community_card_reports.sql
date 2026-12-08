-- 保留原举报与擦除入口，-1 表示整组举报，其余为不可变快照的零基卡片位置。
ALTER TABLE community_reports RENAME TO community_reports_legacy;
CREATE TABLE community_reports (
    report_id TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL, public_deck_id TEXT NOT NULL, public_version BIGINT NOT NULL,
    reason TEXT NOT NULL, created_at_ms BIGINT NOT NULL,
    category TEXT NOT NULL DEFAULT 'other' CHECK (category IN (
        'copyright', 'privacy', 'abuse', 'spam', 'unsafe', 'other', 'incorrect_content', 'unclear', 'licence_attribution'
    )),
    card_index BIGINT NOT NULL DEFAULT -1 CHECK (card_index >= -1),
    resolved_in_version BIGINT CHECK (resolved_in_version IS NULL OR (card_index >= 0 AND resolved_in_version > public_version)),
    PRIMARY KEY (user_id, public_deck_id, public_version, card_index),
    FOREIGN KEY (public_deck_id, public_version) REFERENCES community_versions(public_deck_id, public_version)
);
INSERT INTO community_reports(report_id,user_id,public_deck_id,public_version,reason,created_at_ms,category)
SELECT report_id,user_id,public_deck_id,public_version,reason,created_at_ms,category FROM community_reports_legacy;
DROP TABLE community_reports_legacy;
CREATE INDEX community_reports_open_cards ON community_reports(public_deck_id, public_version, card_index)
    WHERE card_index >= 0 AND resolved_in_version IS NULL;
