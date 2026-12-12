-- Qualify the event_observations table with the store schema for committed GTD event observations prepared by khive_runtime::gtd_audit.
INSERT INTO {schema}.event_observations (
    event_id,
    entity_id,
    referent_kind,
    role,
    position
)
VALUES (?1, ?2, ?3, ?4, ?5)
