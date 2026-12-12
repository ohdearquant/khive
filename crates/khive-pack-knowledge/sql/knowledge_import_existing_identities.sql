SELECT slug, source_uri, properties FROM {schema}.knowledge_atoms WHERE namespace = ?1 AND deleted_at IS NULL
