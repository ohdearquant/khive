SELECT heading, content FROM knowledge_sections
WHERE namespace = ?1 AND atom_id = ?2
ORDER BY sort_order, id
