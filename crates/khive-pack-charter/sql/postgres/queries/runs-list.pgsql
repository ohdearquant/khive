SELECT r.run_id, r.charter_id, r.definition_version, r.assurance, COALESCE(r.terminal_outcome, r.state) AS state, r.current_phase_id, r.parent_run_id, r.created_at_us, r.updated_at_us, s.subject_kind, s.subject_ref
FROM {schema}.charter_runs r JOIN {schema}.charter_subjects s ON s.subject_id = r.subject_id
WHERE r.policy_domain = ?1
    AND r.namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
    )
    AND (?3::text IS NULL OR r.charter_id = ?3::text)
    AND (?4::text IS NULL OR s.subject_kind = ?4::text)
    AND (?5::text IS NULL OR s.subject_ref = ?5::text)
    AND (?6::text IS NULL OR COALESCE(r.terminal_outcome, r.state) = ?6::text)
ORDER BY r.updated_at_us DESC, r.run_id LIMIT ?7
