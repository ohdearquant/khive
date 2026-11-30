DELETE FROM knowledge_passage_generations
WHERE generation = ?1 AND namespace = ?2 AND atom_id = ?3 AND model = ?4
  AND fingerprint = ?5 AND source_bytes = ?6 AND active = 0
