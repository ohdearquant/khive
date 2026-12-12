SELECT COUNT(*) FROM {schema}.events WHERE namespace = ?1 AND verb LIKE 'knowledge.%'
