-- Postgres replaces SQLite rowid joins with primary-key id joins, casts nullable prefix binds to text, and qualifies the store schema.
WITH input(ordinal, raw_ref, is_uuid, prefix) AS (VALUES /* values */)
SELECT input.ordinal AS compose_ordinal,
       CASE WHEN input.is_uuid = 0 AND NOT EXISTS(
           SELECT 1 FROM {schema}.knowledge_atoms slug
           WHERE slug.slug = input.raw_ref AND slug.namespace = ?1 AND slug.deleted_at IS NULL
       ) THEN 1 ELSE 0 END AS compose_prefix,
       atom.*
FROM input
JOIN {schema}.knowledge_atoms atom ON
    atom.id IN (
        SELECT by_id.id FROM {schema}.knowledge_atoms by_id
        WHERE input.is_uuid = 1 AND by_id.id = input.raw_ref
          AND by_id.namespace = ?1 AND by_id.deleted_at IS NULL
        UNION ALL
        SELECT by_slug.id FROM {schema}.knowledge_atoms by_slug
        WHERE input.is_uuid = 0 AND by_slug.slug = input.raw_ref
          AND by_slug.namespace = ?1 AND by_slug.deleted_at IS NULL
        LIMIT 1
    )
    OR atom.id IN (
        SELECT prefixed.id FROM {schema}.knowledge_atoms prefixed
        WHERE input.is_uuid = 0 AND input.prefix IS NOT NULL
          AND NOT EXISTS (
              SELECT 1 FROM {schema}.knowledge_atoms slug
              WHERE slug.slug = input.raw_ref AND slug.namespace = ?1 AND slug.deleted_at IS NULL
          )
          AND prefixed.namespace = ?1 AND prefixed.deleted_at IS NULL
          AND prefixed.id LIKE input.prefix
        LIMIT 2
    )
ORDER BY input.ordinal
