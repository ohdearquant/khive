SELECT a.id, a.name, a.content, a.tags,
       EXISTS (SELECT 1 FROM knowledge_passage_generations g
               WHERE g.namespace = a.namespace AND g.atom_id = a.id)
           AS has_generation,
       EXISTS (SELECT 1 FROM knowledge_passage_generations g
               WHERE g.namespace = a.namespace AND g.atom_id = a.id
               AND g.model = ?3 AND g.fingerprint = ?4 AND g.active = 1)
           AS already_covered
FROM knowledge_atoms a
WHERE a.namespace = ?1 AND a.id > ?2 AND a.deleted_at IS NULL
ORDER BY a.id LIMIT ?5;
