-- Postgres schema-qualified cursor pagination for knowledge atoms, replacing khive_tag_contains with JSONB matching.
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
  )/* seek *//* status_clause */
ORDER BY created_at ASC, id ASC LIMIT /* limit */
