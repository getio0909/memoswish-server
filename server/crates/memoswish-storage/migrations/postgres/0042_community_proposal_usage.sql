-- 账户名额独立于工作区；流水号仅用于分批清理，与提案没有关联。
CREATE TABLE community_proposal_usage (
    id BIGSERIAL PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at_ms BIGINT NOT NULL
);
CREATE INDEX community_proposal_usage_account ON community_proposal_usage(user_id, expires_at_ms);
CREATE INDEX community_proposal_usage_expiry ON community_proposal_usage(expires_at_ms, id);

-- 保留升级时仍在窗口内的代理用量，每次成功提案各计一次。
INSERT INTO community_proposal_usage(user_id, expires_at_ms)
SELECT user_id, expires_at_ms FROM community_proposals
WHERE grant_id IS NOT NULL AND expires_at_ms > CAST(EXTRACT(EPOCH FROM clock_timestamp())*1000 AS BIGINT);
