SELECT id, salience, expires_at
FROM {schema}.notes
WHERE kind = 'memory'
  AND namespace = ?1
  AND deleted_at IS NULL
