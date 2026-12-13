SELECT id, json_extract(properties, '$.to_actor') AS to_actor
FROM notes
WHERE id > ?1
  AND kind = 'message'
  AND deleted_at IS NULL
  AND (json_extract(properties, '$.quarantined') = 'true'
       OR json_type(properties, '$.quarantined') = 'true')
  AND json_type(properties, '$.to_actor') = 'text'
  AND json_extract(properties, '$.to_actor') != ?2
ORDER BY id
LIMIT ?3
