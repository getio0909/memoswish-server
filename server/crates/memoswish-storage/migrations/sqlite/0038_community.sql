-- 公开目录只引用公开身份。清除私有绑定、保留墓碑和副本署名由写事务协调。
CREATE TABLE community_authors (
    public_author_id TEXT PRIMARY KEY NOT NULL,
    banned INTEGER NOT NULL DEFAULT 0 CHECK (banned IN (0, 1))
);
CREATE TABLE community_catalog (
    public_deck_id TEXT PRIMARY KEY NOT NULL,
    public_author_id TEXT NOT NULL REFERENCES community_authors(public_author_id),
    current_version BIGINT NOT NULL CHECK (current_version > 0),
    visibility TEXT NOT NULL CHECK (visibility IN ('published', 'unpublished', 'tombstone')),
    taken_down INTEGER NOT NULL DEFAULT 0 CHECK (taken_down IN (0, 1)),
    added_by_count BIGINT NOT NULL DEFAULT 0 CHECK (added_by_count >= 0)
);
CREATE INDEX community_catalog_author ON community_catalog(public_author_id, public_deck_id);
CREATE TABLE community_versions (
    public_deck_id TEXT NOT NULL REFERENCES community_catalog(public_deck_id),
    public_version BIGINT NOT NULL CHECK (public_version > 0),
    snapshot_json TEXT NOT NULL,
    published_at_ms BIGINT NOT NULL,
    PRIMARY KEY (public_deck_id, public_version)
);

-- 以下绑定仅供发布、审批和擦除使用，目录读取不访问它们。
CREATE TABLE community_author_bindings (
    tenant_id TEXT NOT NULL, user_id TEXT NOT NULL,
    public_author_id TEXT NOT NULL UNIQUE REFERENCES community_authors(public_author_id),
    pseudonym TEXT NOT NULL,
    PRIMARY KEY (tenant_id, user_id)
);
CREATE INDEX community_binding_user ON community_author_bindings(user_id, tenant_id);
CREATE TABLE community_source_decks (
    public_deck_id TEXT PRIMARY KEY NOT NULL REFERENCES community_catalog(public_deck_id),
    tenant_id TEXT NOT NULL, source_deck_id TEXT NOT NULL
);
CREATE INDEX community_source_tenant ON community_source_decks(tenant_id, source_deck_id);
CREATE TABLE community_proposals (
    proposal_id TEXT PRIMARY KEY NOT NULL, tenant_id TEXT NOT NULL, user_id TEXT NOT NULL,
    client_id TEXT, grant_id TEXT,
    canonical_json TEXT NOT NULL,
    snapshot_digest TEXT NOT NULL CHECK (length(snapshot_digest) = 64),
    omitted_items_json TEXT NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected')),
    receipt_json TEXT,
    CHECK ((status = 'approved') = (receipt_json IS NOT NULL)),
    CHECK ((client_id IS NULL) = (grant_id IS NULL))
);
CREATE INDEX community_pending_proposals ON community_proposals(user_id, status, expires_at_ms);

-- 复制按目标工作区和公开版本幂等，去重人数独立按账户与作品记账。
CREATE TABLE community_forks (
    tenant_id TEXT NOT NULL, public_deck_id TEXT NOT NULL, public_version BIGINT NOT NULL CHECK (public_version > 0),
    deck_id TEXT NOT NULL, attribution_json TEXT NOT NULL,
    PRIMARY KEY (tenant_id, public_deck_id, public_version)
);
CREATE TABLE community_additions (
    public_deck_id TEXT NOT NULL REFERENCES community_catalog(public_deck_id), user_id TEXT NOT NULL,
    PRIMARY KEY (public_deck_id, user_id)
);
CREATE TABLE community_subscriptions (
    user_id TEXT NOT NULL, public_deck_id TEXT NOT NULL REFERENCES community_catalog(public_deck_id),
    PRIMARY KEY (user_id, public_deck_id)
);
CREATE TABLE community_hidden_decks (
    user_id TEXT NOT NULL, public_deck_id TEXT NOT NULL REFERENCES community_catalog(public_deck_id),
    PRIMARY KEY (user_id, public_deck_id)
);
CREATE TABLE community_blocked_authors (
    user_id TEXT NOT NULL, public_author_id TEXT NOT NULL REFERENCES community_authors(public_author_id),
    PRIMARY KEY (user_id, public_author_id)
);
CREATE TABLE community_reports (
    report_id TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL, public_deck_id TEXT NOT NULL, public_version BIGINT NOT NULL,
    reason TEXT NOT NULL, created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (user_id, public_deck_id, public_version),
    FOREIGN KEY (public_deck_id, public_version) REFERENCES community_versions(public_deck_id, public_version)
);
CREATE TABLE community_bans (
    user_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('publication', 'account'))
);
CREATE TABLE community_moderation_audit (
    audit_id TEXT PRIMARY KEY NOT NULL, operator_user_id TEXT NOT NULL,
    action TEXT NOT NULL, target_id TEXT NOT NULL, public_version BIGINT,
    reason TEXT NOT NULL, result TEXT NOT NULL, created_at_ms BIGINT NOT NULL
);
CREATE TABLE account_feed_preferences (
    user_id TEXT PRIMARY KEY NOT NULL,
    only_own_knowledge INTEGER NOT NULL DEFAULT 0 CHECK (only_own_knowledge IN (0, 1))
);
