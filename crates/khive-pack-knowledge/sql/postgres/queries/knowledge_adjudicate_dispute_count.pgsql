-- Postgres replaces SQLite json_set/json_extract with jsonb_set/->> and GREATEST on the TEXT properties column.
UPDATE {schema}.knowledge_atoms
SET properties = jsonb_set(
    COALESCE(properties, '{}')::jsonb,
    '{dispute_count}',
    to_jsonb(
        GREATEST(
            COALESCE((COALESCE(properties, '{}')::jsonb ->> 'dispute_count')::bigint, 0) - /* affected */,
            0
        )
    ),
    true
)::text
WHERE id = ?1 AND namespace = ?2
