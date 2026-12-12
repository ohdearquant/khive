-- Postgres schema-qualified cursor pagination for knowledge domains.
SELECT /* columns */ FROM {schema}.knowledge_domains
WHERE namespace = ?1 AND deleted_at IS NULL/* seek *//* status_clause */
ORDER BY created_at ASC, id ASC LIMIT /* limit */
