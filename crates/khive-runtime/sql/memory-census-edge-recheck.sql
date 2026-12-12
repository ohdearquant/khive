SELECT source_id, target_id, target_backend
FROM graph_edges
WHERE id = ?1 AND namespace = ?2 AND relation = 'supersedes' AND deleted_at IS NULL
LIMIT 1;
