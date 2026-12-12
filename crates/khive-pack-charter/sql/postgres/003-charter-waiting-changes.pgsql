-- Charter waiting change log, snapshot view and update triggers in Postgres
-- form (ADR-228).

CREATE TABLE IF NOT EXISTS {schema}.charter_waiting_changes (
    commit_order  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    policy_domain TEXT COLLATE "C" NOT NULL,
    namespace     TEXT COLLATE "C" NOT NULL,
    run_id        TEXT COLLATE "C" NOT NULL,
    revision      BIGINT NOT NULL CHECK (revision >= 0),
    view_bytes    TEXT NOT NULL,
    FOREIGN KEY (policy_domain, run_id)
        REFERENCES {schema}.charter_runs (policy_domain, run_id)
);

CREATE INDEX IF NOT EXISTS charter_waiting_changes_scope
    ON {schema}.charter_waiting_changes (policy_domain, namespace, commit_order);

CREATE OR REPLACE VIEW {schema}.charter_waiting_snapshot AS
SELECT
    r.policy_domain,
    r.namespace,
    r.run_id,
    r.revision,
    pg_catalog.json_build_object(
        'run_id', r.run_id,
        'charter', r.charter_id,
        'version', r.definition_version,
        'assurance', r.assurance,
        'parent_run_id', r.parent_run_id,
        'subject', pg_catalog.json_build_object('kind', s.subject_kind, 'ref', s.subject_ref),
        'phase', p.phase_id,
        'state', COALESCE(r.terminal_outcome, r.state),
        'round', COALESCE(p.round, 0),
        'assignee_kind', p.assignee_kind,
        'assignee', p.assignee,
        'owed_by', '[]'::json,
        'candidate', pg_catalog.convert_from(r.candidate_bytes, 'UTF8')::json,
        'waiting_on', CASE WHEN p.waiting_on IS NULL THEN NULL::json ELSE p.waiting_on::json END,
        'since_us', COALESCE(p.updated_at_us, r.updated_at_us),
        'revision', r.revision,
        'evaluation', pg_catalog.json_build_object(
            'phase', p.phase_id,
            'status', CASE
                WHEN r.state <> 'open' THEN COALESCE(r.terminal_outcome, r.state)
                ELSE COALESCE(p.state, 'waiting')
            END,
            'failing_gate_ids', COALESCE((
                SELECT pg_catalog.json_agg(blocked.value -> 'require')
                FROM pg_catalog.jsonb_array_elements(
                    CASE
                        WHEN p.waiting_on IS NOT NULL
                            AND pg_catalog.jsonb_typeof(p.waiting_on::jsonb -> 'blocked') = 'array'
                        THEN p.waiting_on::jsonb -> 'blocked'
                        ELSE '[]'::jsonb
                    END
                ) AS blocked(value)
                WHERE blocked.value -> 'require' IS NOT NULL
                  AND blocked.value -> 'require' <> 'null'::jsonb
            ), '[]'::json),
            'reason', CASE WHEN p.waiting_on IS NULL THEN NULL::json ELSE p.waiting_on::json END
        )
    )::text AS view_bytes
FROM {schema}.charter_runs AS r
JOIN {schema}.charter_subjects AS s
    ON s.subject_id = r.subject_id
LEFT JOIN {schema}.charter_phases AS p
    ON p.policy_domain = r.policy_domain
    AND p.run_id = r.run_id
    AND p.phase_id = r.current_phase_id;

CREATE OR REPLACE FUNCTION {schema}.charter_waiting_changes_lock_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_catalog.pg_advisory_xact_lock(
        pg_catalog.hashtext('khive-pack-charter/waiting-changes/1/{schema}.charter_waiting_changes'),
        pg_catalog.hashtext('khive-pack-charter/waiting-changes/2/{schema}.charter_waiting_changes')
    );
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER charter_waiting_changes_serialize_insert
BEFORE INSERT ON {schema}.charter_waiting_changes
FOR EACH STATEMENT
EXECUTE FUNCTION {schema}.charter_waiting_changes_lock_insert();

CREATE OR REPLACE FUNCTION {schema}.charter_waiting_changes_on_run_update() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO {schema}.charter_waiting_changes (
        policy_domain, namespace, run_id, revision, view_bytes
    )
    SELECT policy_domain, namespace, run_id, revision, view_bytes
    FROM {schema}.charter_waiting_snapshot
    WHERE policy_domain = NEW.policy_domain
      AND run_id = NEW.run_id;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER charter_waiting_changes_run_update
AFTER UPDATE ON {schema}.charter_runs
FOR EACH ROW
WHEN (
    NEW.revision <> OLD.revision
    OR NEW.state <> OLD.state
    OR NEW.terminal_outcome IS DISTINCT FROM OLD.terminal_outcome
    OR NEW.current_phase_id IS DISTINCT FROM OLD.current_phase_id
)
EXECUTE FUNCTION {schema}.charter_waiting_changes_on_run_update();

CREATE OR REPLACE FUNCTION {schema}.charter_waiting_changes_on_phase_update() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO {schema}.charter_waiting_changes (
        policy_domain, namespace, run_id, revision, view_bytes
    )
    SELECT policy_domain, namespace, run_id, revision, view_bytes
    FROM {schema}.charter_waiting_snapshot
    WHERE policy_domain = NEW.policy_domain
      AND run_id = NEW.run_id;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER charter_waiting_changes_phase_update
AFTER UPDATE ON {schema}.charter_phases
FOR EACH ROW
WHEN (
    NEW.state <> OLD.state
    OR NEW.round IS DISTINCT FROM OLD.round
    OR NEW.waiting_on IS DISTINCT FROM OLD.waiting_on
    OR NEW.revision <> OLD.revision
)
EXECUTE FUNCTION {schema}.charter_waiting_changes_on_phase_update();
