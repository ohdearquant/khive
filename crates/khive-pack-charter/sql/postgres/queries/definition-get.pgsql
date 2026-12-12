SELECT charter_id, version, definition_digest, definition_bytes, namespace
FROM {schema}.charter_definitions
WHERE policy_domain = ?1 AND charter_id = ?2 AND version = ?3
    AND (?4::text IS NULL OR namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(COALESCE(?4::text, '[]')::jsonb) AS t(value)
    ))
