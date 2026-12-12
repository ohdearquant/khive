-- Postgres replaces SQLite's khive_tag_contains UDF with JSONB string-array matching and qualifies the store schema.
SELECT /* columns */ FROM {schema}.knowledge_atoms
WHERE namespace = ?1 AND deleted_at IS NULL
  AND NOT (
      CASE
          WHEN pg_input_is_valid(tags, 'jsonb') THEN
              CASE
                  WHEN jsonb_typeof(tags::jsonb) = 'array'
                       AND NOT EXISTS (
                           SELECT 1 FROM jsonb_array_elements(tags::jsonb) AS elem
                           WHERE jsonb_typeof(elem) <> 'string'
                       )
                  THEN EXISTS (
                      SELECT 1 FROM jsonb_array_elements_text(tags::jsonb) AS elem
                      WHERE elem = 'type:domain'
                  )
                  ELSE position('type:domain' IN tags) > 0
              END
          ELSE position('type:domain' IN tags) > 0
      END
  )/* status_clause */
ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3
