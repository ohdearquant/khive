UPDATE notes
SET properties = json_set(properties, '$.to_actor', ?2, '$.quarantine_readdressed_from', ?3),
    updated_at = ?4
WHERE id = ?1
  AND namespace = ?5
  AND kind = 'message'
  AND deleted_at IS NULL
  AND CASE WHEN json_valid(properties) = 1
           THEN (json_extract(properties, '$.quarantined') = 'true'
                 OR json_type(properties, '$.quarantined') = 'true')
                AND json_type(properties, '$.to_actor') = 'text'
                AND json_extract(properties, '$.to_actor') = ?3
           ELSE 0 END