-- Postgres schema-qualified offset list projection for knowledge domains.
SELECT /* columns */ FROM {schema}.knowledge_domains
WHERE namespace = ?1 AND deleted_at IS NULL
ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3
