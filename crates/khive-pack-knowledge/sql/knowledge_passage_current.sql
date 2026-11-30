SELECT 1
FROM knowledge_passage_generations AS g
JOIN knowledge_atoms AS a ON a.id = g.atom_id AND a.namespace = g.namespace
WHERE g.generation = ?1 AND g.namespace = ?2 AND g.atom_id = ?3 AND g.model = ?4
  AND g.fingerprint = ?5 AND g.source_bytes = ?6 AND g.active = 0 AND a.deleted_at IS NULL
