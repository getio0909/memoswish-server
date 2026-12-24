-- 每日新卡上限按学习者本地日期计数；计数只在发页事务中推进，与复习记录无关。
ALTER TABLE learner_preferences ADD COLUMN new_cards_per_day BIGINT CHECK(new_cards_per_day BETWEEN 0 AND 1000);
ALTER TABLE learner_preferences ADD COLUMN utc_offset_minutes BIGINT NOT NULL DEFAULT 0 CHECK(utc_offset_minutes BETWEEN -840 AND 840);
ALTER TABLE learner_preferences ADD COLUMN new_cards_day BIGINT NOT NULL DEFAULT 0;
ALTER TABLE learner_preferences ADD COLUMN new_cards_issued BIGINT NOT NULL DEFAULT 0 CHECK(new_cards_issued>=0);
