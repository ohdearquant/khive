SELECT entity_id, namespace, source_version, generation, first_pending_at, targets_json
FROM pending_entity_indexes
WHERE entity_id = ?1
  AND CASE WHEN generation = ?2 AND (octet_length(entity_id) + octet_length(namespace)
       + octet_length(generation) + octet_length(targets_json) + 16) = ?3
      THEN EXISTS (
          SELECT 1 FROM json_each(targets_json) AS target
          WHERE json_type(target.value, '$.done') = 'false'
            AND json_type(target.value, '$.next_eligible_at') = 'integer'
            AND json_extract(target.value, '$.next_eligible_at') <= ?4
      ) ELSE 0 END;
