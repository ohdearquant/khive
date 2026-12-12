SELECT request_digest, result_bytes, verb, run_id
FROM {schema}.charter_commands
WHERE caller = ?1 AND (
    (?3::bigint = 0 AND request_id = ?2)
    OR (?3::bigint = 1 AND run_id = ?2 AND verb = 'charter.start')
)
    AND (?4::text IS NULL OR policy_domain = ?4::text)
    AND (?5::text IS NULL OR namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(COALESCE(?5::text, '[]')::jsonb) AS t(value)
    ))
ORDER BY created_at_us DESC
LIMIT 1
