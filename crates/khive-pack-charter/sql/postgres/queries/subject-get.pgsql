SELECT s.policy_domain, s.namespace, s.subject_id, s.subject_kind, s.subject_ref, s.subject_epoch, s.candidate_bytes, s.revision,
    (SELECT COALESCE(
        pg_catalog.json_agg(pg_catalog.json_build_object('policy_domain', r.policy_domain, 'namespace', r.namespace)),
        '[]'::json
    )::text
     FROM {schema}.charter_runs r WHERE r.subject_id = s.subject_id) AS run_scopes
FROM {schema}.charter_subjects s
WHERE s.subject_kind = ?1 AND s.subject_ref = ?2
