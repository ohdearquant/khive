SELECT id, json_extract(properties, '$.to_actor') AS to_actor
FROM notes
WHERE id > ?1
  AND namespace = ?4
  AND kind = 'message'
  AND deleted_at IS NULL
  AND CASE WHEN json_valid(properties) = 1
           THEN (json_extract(properties, '$.quarantined') = 'true'
                 OR json_type(properties, '$.quarantined') = 'true')
                AND json_type(properties, '$.to_actor') = 'text'
                AND json_extract(properties, '$.to_actor') != ?2
           ELSE 0 END
ORDER BY id
LIMIT ?3