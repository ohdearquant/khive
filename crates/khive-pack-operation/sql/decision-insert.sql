INSERT INTO {schema}.operation_slot_decisions (
    namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision,
    slot, reason, decided_by, decided_at_us, supersedes
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
