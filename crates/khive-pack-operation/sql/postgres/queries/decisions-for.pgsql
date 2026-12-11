-- Postgres has no SQLite rowid; order ties by decision_id (UUIDv7, monotonic within a timestamp).
SELECT decision_id, subject_ids, type_version, form_revision, slot, reason, decided_by,
    decided_at_us, supersedes
FROM {schema}.operation_slot_decisions
WHERE namespace = ?1 AND definition_id = ?2 AND form_id = ?3
ORDER BY decided_at_us, decision_id
