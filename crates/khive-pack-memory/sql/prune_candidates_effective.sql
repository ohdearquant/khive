SELECT id, salience, decay_factor, created_at, expires_at, properties
FROM {schema}.notes
WHERE kind = 'memory'
  AND namespace = ?1
  AND deleted_at IS NULL
