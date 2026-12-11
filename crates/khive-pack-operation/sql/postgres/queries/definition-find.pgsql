-- Postgres uses jsonb_array_elements_text in place of json_each and explicit casts for nullable parameters.
SELECT namespace, definition_id, version, kind, digest, definition_bytes
FROM {schema}.operation_definitions
WHERE definition_id = ?1 AND kind = 'operation_type'
    AND namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
    )
    AND (?3::text IS NULL OR namespace = ?3::text)
    AND (?4::bigint IS NULL OR version = ?4::bigint)
ORDER BY namespace, version DESC
