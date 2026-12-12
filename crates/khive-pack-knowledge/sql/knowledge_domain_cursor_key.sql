SELECT created_at, id FROM {schema}.knowledge_domains WHERE namespace = ?1 AND id = ?2 LIMIT 1
