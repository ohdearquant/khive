SELECT edge.relation, COUNT(*)
FROM graph_edges edge
JOIN entities source ON source.id = edge.source_id AND source.deleted_at IS NULL
JOIN entities target ON target.id = edge.target_id AND target.deleted_at IS NULL
WHERE edge.deleted_at IS NULL AND edge.target_backend IS NULL
GROUP BY edge.relation
