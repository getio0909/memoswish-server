-- 旧版的作品级下架仍然生效，逐版治理独立于不可变快照正文。
ALTER TABLE community_versions ADD COLUMN taken_down INTEGER NOT NULL DEFAULT 0 CHECK (taken_down IN (0,1));
ALTER TABLE community_reports ADD COLUMN category TEXT NOT NULL DEFAULT 'other'
    CHECK (category IN ('copyright','privacy','abuse','spam','unsafe','other'));

CREATE TRIGGER community_audit_no_update BEFORE UPDATE ON community_moderation_audit
BEGIN SELECT RAISE(ABORT, 'moderation audit is append-only'); END;
CREATE TRIGGER community_audit_no_delete BEFORE DELETE ON community_moderation_audit
BEGIN SELECT RAISE(ABORT, 'moderation audit is append-only'); END;
-- 即使连接未启用递归触发器，也不能用 REPLACE 覆写已有审计行。
CREATE TRIGGER community_audit_no_replace BEFORE INSERT ON community_moderation_audit
WHEN EXISTS (SELECT 1 FROM community_moderation_audit WHERE audit_id=NEW.audit_id OR rowid=NEW.rowid)
BEGIN SELECT RAISE(ABORT, 'moderation audit is append-only'); END;
