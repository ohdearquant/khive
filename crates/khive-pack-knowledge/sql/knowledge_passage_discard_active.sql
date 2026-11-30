DELETE FROM knowledge_passage_generations
WHERE namespace = ?1 AND atom_id = ?2 AND active = 1
