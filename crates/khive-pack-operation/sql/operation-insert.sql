INSERT INTO {schema}.operations
    (operation_id, namespace, definition_namespace, definition_id, definition_version,
     definition_digest, parent_operation_id, opened_by, opened_at_us, recorded_at_us)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
