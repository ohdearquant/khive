SELECT name, version, source_digest, source_bytes
FROM {schema}.charter_vocabularies
WHERE policy_domain = ?1
    AND namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
    )
ORDER BY name, version
