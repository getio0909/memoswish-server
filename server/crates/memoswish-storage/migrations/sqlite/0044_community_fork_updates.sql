-- 保留起始版本与卡组的对应关系。升级后仍可另建同一版本的独立副本。
ALTER TABLE community_forks RENAME TO community_forks_legacy;
CREATE TABLE community_forks (
    tenant_id TEXT NOT NULL,
    public_deck_id TEXT NOT NULL,
    public_version BIGINT NOT NULL CHECK (public_version > 0),
    deck_id TEXT NOT NULL,
    attribution_json TEXT NOT NULL,
    card_map_json TEXT,
    PRIMARY KEY (tenant_id, deck_id)
);
INSERT INTO community_forks (tenant_id, public_deck_id, public_version, deck_id, attribution_json)
SELECT tenant_id, public_deck_id, public_version, deck_id, attribution_json FROM community_forks_legacy;
DROP TABLE community_forks_legacy;
CREATE INDEX community_forks_source ON community_forks(tenant_id, public_deck_id, public_version);

-- 每次升级保留原版署名、卡片映射和可重放回执。删除私有卡组时一并清理。
CREATE TABLE community_fork_updates (
    tenant_id TEXT NOT NULL,
    deck_id TEXT NOT NULL,
    public_deck_id TEXT NOT NULL,
    public_version BIGINT NOT NULL CHECK (public_version > 0),
    attribution_json TEXT NOT NULL,
    card_map_json TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    PRIMARY KEY (tenant_id, deck_id, public_version),
    FOREIGN KEY (tenant_id, deck_id) REFERENCES decks(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX community_fork_updates_source ON community_fork_updates(tenant_id, public_deck_id, public_version);
