SELECT entity_id, generation, first_pending_at,
       octet_length(entity_id) + octet_length(namespace)
       + octet_length(generation) + octet_length(targets_json) + 16 AS record_bytes
FROM pending_entity_indexes INDEXED BY idx_pending_entity_indexes_order
WHERE (first_pending_at, entity_id) > (?1, ?2)
ORDER BY first_pending_at, entity_id
LIMIT ?3;
