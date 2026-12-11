INSERT INTO {schema}.operation_definitions
    (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us,
     published_by, proposal_id)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
