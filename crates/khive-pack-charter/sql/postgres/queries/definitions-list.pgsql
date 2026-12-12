SELECT charter_id, version, definition_digest, gate_registry_digest, created_at_us
FROM {schema}.charter_definitions
WHERE policy_domain = ?1
    AND namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
    )
ORDER BY charter_id, version
