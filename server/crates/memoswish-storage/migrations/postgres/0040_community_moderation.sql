-- 旧版的作品级下架仍然生效，逐版治理独立于不可变快照正文。
ALTER TABLE community_versions ADD COLUMN taken_down INTEGER NOT NULL DEFAULT 0 CHECK (taken_down IN (0,1));
ALTER TABLE community_reports ADD COLUMN category TEXT NOT NULL DEFAULT 'other'
    CHECK (category IN ('copyright','privacy','abuse','spam','unsafe','other'));

CREATE FUNCTION protect_community_audit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'moderation audit is append-only';
END;
$$;
CREATE TRIGGER community_audit_append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON community_moderation_audit
FOR EACH STATEMENT EXECUTE FUNCTION protect_community_audit();
