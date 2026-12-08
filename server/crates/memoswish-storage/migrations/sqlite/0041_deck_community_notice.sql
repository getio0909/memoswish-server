-- 便携导入的作品署名随私有卡组保存，随卡组删除。
ALTER TABLE decks ADD COLUMN community_notice TEXT;

-- 旧导入可能仅有一张卡携带完整署名。只从同租户、同卡组的有效正文恢复。
WITH notices AS (
    SELECT tenant_id, deck_id, id,
           body->'attributes'->'community_origin' AS origin,
           body->'attributes'->'community_attribution' AS attr
    FROM cards
    WHERE json_type(body, '$.attributes.community_attribution') = 'object'
), carriers AS (
    SELECT tenant_id, deck_id,
           json_object('origin', json_object('public_deck_id', origin->>'public_deck_id',
                                             'public_version', origin->>'public_version'),
                       'attribution', json(attr)) AS notice,
           row_number() OVER (PARTITION BY tenant_id, deck_id ORDER BY id) AS position
    FROM notices
    WHERE json_type(origin, '$.public_deck_id') = 'text' AND trim(origin->>'public_deck_id') <> ''
      AND json_type(origin, '$.public_version') = 'integer' AND origin->>'public_version' BETWEEN 1 AND 4294967295
      AND json_type(attr, '$.author.public_author_id') = 'text' AND json_type(attr, '$.author.pseudonym') = 'text'
      AND attr->>'license' = 'CC-BY-SA-4.0' AND json_type(attr, '$.credits') = 'text'
      AND json_type(attr, '$.sources') = 'array'
      AND NOT EXISTS (SELECT 1 FROM json_each(attr, '$.sources') WHERE type <> 'text')
      AND json_type(attr, '$.rights_statement') = 'text' AND json_type(attr, '$.modification_note') = 'text'
)
UPDATE decks SET community_notice = carriers.notice
FROM carriers WHERE carriers.position = 1 AND decks.tenant_id = carriers.tenant_id AND decks.id = carriers.deck_id;
