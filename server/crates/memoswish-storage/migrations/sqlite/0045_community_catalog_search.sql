-- 固定行号不随 VACUUM 变动。索引候选仍要通过当前版本和可见性检查。
CREATE TABLE community_search_keys (
    id INTEGER PRIMARY KEY,
    public_deck_id TEXT NOT NULL,
    public_version INTEGER NOT NULL,
    UNIQUE (public_deck_id, public_version),
    FOREIGN KEY (public_deck_id, public_version) REFERENCES community_versions(public_deck_id, public_version)
);
CREATE VIRTUAL TABLE community_search_fts USING fts5(
    snapshot, content='', tokenize='trigram case_sensitive 1'
);
INSERT INTO community_search_keys(public_deck_id, public_version)
SELECT public_deck_id, public_version FROM community_versions;
INSERT INTO community_search_fts(rowid, snapshot)
SELECT k.id, lower(v.snapshot_json)
FROM community_search_keys k JOIN community_versions v USING (public_deck_id, public_version);

CREATE TRIGGER community_search_insert AFTER INSERT ON community_versions
BEGIN
    INSERT INTO community_search_keys(public_deck_id, public_version) VALUES (NEW.public_deck_id, NEW.public_version);
    INSERT INTO community_search_fts(rowid, snapshot) VALUES (last_insert_rowid(), lower(NEW.snapshot_json));
END;
CREATE TRIGGER community_search_delete BEFORE DELETE ON community_versions
BEGIN
    INSERT INTO community_search_fts(community_search_fts, rowid, snapshot)
    SELECT 'delete', id, lower(OLD.snapshot_json) FROM community_search_keys
    WHERE public_deck_id=OLD.public_deck_id AND public_version=OLD.public_version;
    DELETE FROM community_search_keys WHERE public_deck_id=OLD.public_deck_id AND public_version=OLD.public_version;
END;
CREATE TRIGGER community_search_update AFTER UPDATE OF snapshot_json ON community_versions
BEGIN
    INSERT INTO community_search_fts(community_search_fts, rowid, snapshot)
    SELECT 'delete', id, lower(OLD.snapshot_json) FROM community_search_keys
    WHERE public_deck_id=OLD.public_deck_id AND public_version=OLD.public_version;
    INSERT INTO community_search_fts(rowid, snapshot)
    SELECT id, lower(NEW.snapshot_json) FROM community_search_keys
    WHERE public_deck_id=NEW.public_deck_id AND public_version=NEW.public_version;
END;
