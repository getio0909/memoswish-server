-- 保留起始版本与卡组的对应关系。升级后仍可另建同一版本的独立副本。
ALTER TABLE community_forks DROP CONSTRAINT community_forks_pkey;
ALTER TABLE community_forks ADD PRIMARY KEY (tenant_id, deck_id);
ALTER TABLE community_forks ADD COLUMN card_map_json TEXT;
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
