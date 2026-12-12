-- Postgres requires explicit ::text casts on nullable filter parameters.
SELECT id, scope, kind, value, source, created_by, created_at, reason
FROM {schema}.comm_suppression
WHERE (?1::text IS NULL OR scope = ?1::text)
  AND (?2::text IS NULL OR kind = ?2::text)
ORDER BY created_at DESC, id ASC
LIMIT ?3 OFFSET ?4
