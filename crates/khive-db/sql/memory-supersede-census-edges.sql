-- ?1: one caller-readable namespace, ?2: exclusive UUID boundary or ''.
-- ?3: remaining row budget, 0..=1000. Endpoint reads consume additional budget.
SELECT id, namespace, source_id, target_id, target_backend
FROM graph_edges INDEXED BY idx_memory_census_edges
WHERE namespace = ?1 AND relation = 'supersedes' AND deleted_at IS NULL AND id > ?2
ORDER BY id
LIMIT CASE WHEN typeof(?3) = 'integer' AND ?3 BETWEEN 0 AND 1000 THEN ?3 ELSE 0 END;
