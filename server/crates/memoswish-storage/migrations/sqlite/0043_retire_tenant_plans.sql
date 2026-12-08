-- 保留兼容字段及未知值原有的外部解释拒绝行为，归一化已发布的旧套餐。
UPDATE tenants SET plan = 'self_hosted' WHERE plan IN ('free', 'pro', 'team');
