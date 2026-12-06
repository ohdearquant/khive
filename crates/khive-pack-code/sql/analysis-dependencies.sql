SELECT edge.source_id, edge.target_id
FROM graph_edges edge
JOIN entities source ON source.id = edge.source_id AND source.deleted_at IS NULL
JOIN entities target ON target.id = edge.target_id AND target.deleted_at IS NULL
WHERE edge.deleted_at IS NULL AND edge.target_backend IS NULL
  AND edge.relation = 'depends_on'
  AND source.kind = 'concept' AND source.entity_type = 'module'
  AND target.kind = 'concept' AND target.entity_type = 'module'
