SELECT entity_id, namespace, source_version, generation, first_pending_at, targets_json
FROM pending_entity_indexes
WHERE entity_id = ?1 AND generation = ?2 AND (octet_length(entity_id) + octet_length(namespace)
       + octet_length(generation) + octet_length(targets_json) + 16) = ?3;
