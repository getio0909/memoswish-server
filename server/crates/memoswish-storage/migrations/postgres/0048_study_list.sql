-- 学习清单按学习者与卡组记录；没有记录的卡组都在清单内，升级不会改变任何人的学习队列。
-- 移出清单只影响「全部」的投放与到期计数，不改动 FSRS 记忆、复习历史和卡片本身。
CREATE TABLE learner_deck_controls (
 tenant_id TEXT NOT NULL, user_id TEXT NOT NULL, deck_id TEXT NOT NULL,
 excluded BIGINT NOT NULL DEFAULT 0 CHECK(excluded IN (0,1)),
 revision BIGINT NOT NULL DEFAULT 0 CHECK(revision>=0),
 PRIMARY KEY(tenant_id,user_id,deck_id),
 FOREIGN KEY(tenant_id,user_id) REFERENCES tenant_memberships(tenant_id,user_id) ON DELETE CASCADE,
 FOREIGN KEY(tenant_id,deck_id) REFERENCES decks(tenant_id,id) ON DELETE CASCADE
);
