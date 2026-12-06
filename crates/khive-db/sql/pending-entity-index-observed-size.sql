SELECT octet_length(entity_id) + octet_length(namespace)
       + octet_length(generation) + octet_length(targets_json) + 16 AS record_bytes
FROM pending_entity_indexes WHERE entity_id = ?1 AND generation = ?2;
