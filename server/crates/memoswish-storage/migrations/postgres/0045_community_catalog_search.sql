-- 用内置 GIN 和 tsvector 索引字符三元组。散列限制词典大小，精确匹配在读取层完成。
CREATE FUNCTION community_search_grams(body TEXT) RETURNS TEXT[]
LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE
AS $search$
    SELECT COALESCE(array_agg(DISTINCT left(md5(gram), 4)), ARRAY[]::TEXT[])
    FROM (
        SELECT chr || lead(chr, 1) OVER chars || lead(chr, 2) OVER chars AS gram
        FROM regexp_split_to_table(
            translate(body, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz'), ''
        ) WITH ORDINALITY AS letters(chr, pos)
        WINDOW chars AS (ORDER BY pos)
    ) AS grams
    WHERE gram IS NOT NULL;
$search$;

CREATE INDEX community_search_gin ON community_versions
    USING GIN (array_to_tsvector(community_search_grams(snapshot_json)));
