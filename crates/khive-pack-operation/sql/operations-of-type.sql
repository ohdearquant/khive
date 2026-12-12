SELECT operation_id, namespace, definition_namespace, definition_id, definition_version,
    definition_digest, parent_operation_id, opened_by, opened_at_us, recorded_at_us,
    opened_unapproved, opened_as_of_us
FROM operations
WHERE namespace = ?1 AND definition_id = ?2
ORDER BY opened_at_us, operation_id
LIMIT ?3