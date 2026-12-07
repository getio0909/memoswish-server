-- 便携导入的作品署名随私有卡组保存，随卡组删除。
ALTER TABLE decks ADD COLUMN community_notice TEXT;

-- 旧导入可能仅有一张卡携带完整署名。只从同租户、同卡组的有效正文恢复。
WITH notices AS (
    SELECT tenant_id, deck_id, id,
           body->'attributes'->'community_origin' AS origin,
           body->'attributes'->'community_attribution' AS attr
    FROM cards
    WHERE jsonb_typeof(body->'attributes'->'community_attribution') = 'object'
), carriers AS (
    SELECT DISTINCT ON (tenant_id, deck_id) tenant_id, deck_id,
           jsonb_build_object('origin', jsonb_build_object('public_deck_id', origin->'public_deck_id',
                                                           'public_version', origin->'public_version'),
                              'attribution', attr)::text AS notice
    FROM notices
    WHERE jsonb_typeof(origin->'public_deck_id') = 'string' AND trim(origin->>'public_deck_id') <> ''
      AND jsonb_typeof(origin->'public_version') = 'number' AND origin->>'public_version' ~ '^[1-9][0-9]{0,9}$'
      AND origin->'public_version' <= '4294967295'::jsonb
      AND jsonb_typeof(attr->'author'->'public_author_id') = 'string' AND jsonb_typeof(attr->'author'->'pseudonym') = 'string'
      AND attr->>'license' = 'CC-BY-SA-4.0' AND jsonb_typeof(attr->'credits') = 'string'
      AND jsonb_typeof(attr->'sources') = 'array' AND NOT (attr->'sources' @? '$[*] ? (@.type() != "string")')
      AND jsonb_typeof(attr->'rights_statement') = 'string' AND jsonb_typeof(attr->'modification_note') = 'string'
    ORDER BY tenant_id, deck_id, id
)
UPDATE decks SET community_notice = carriers.notice
FROM carriers WHERE decks.tenant_id = carriers.tenant_id AND decks.id = carriers.deck_id;
