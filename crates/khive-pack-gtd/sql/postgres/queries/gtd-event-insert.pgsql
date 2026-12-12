-- Qualify the events table with the store schema for committed GTD write events prepared by khive_runtime::gtd_audit.
INSERT INTO {schema}.events (
    id,
    namespace,
    verb,
    substrate,
    actor,
    kind,
    outcome,
    payload,
    payload_schema_version,
    profile_state_version,
    duration_us,
    target_id,
    session_id,
    aggregate_kind,
    aggregate_id,
    created_at,
    op_index,
    ref_resolution
)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
