SELECT 1
FROM knowledge_passage_generations AS g
JOIN knowledge_atoms AS a ON a.id = g.atom_id AND a.namespace = g.namespace
WHERE g.namespace = ?1 AND g.atom_id = ?2 AND g.model = ?3 AND g.fingerprint = ?4
  AND g.active = 1 AND a.deleted_at IS NULL
