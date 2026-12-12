-- Channel-scoped note external-id deduplication and preservation-mode entity
-- version imports (ADR-228).
--
-- 1. Partial unique index matching SQLite migration 042 so concurrent
--    try_insert_note callers deduplicate atomically in the database.
-- 2. Update entities_version_guard() so its INSERT arm admits any version >= 1
--    when the transaction-local setting khive.import_versions is 'on' and the
--    current role is a member of the table owner, while leaving normal inserts
--    (version = 1), non-owner inserts, and both UPDATE arms unchanged.

CREATE UNIQUE INDEX IF NOT EXISTS idx_comm_message_external_id
    ON {schema}.notes (
        namespace,
        kind,
        ((properties::jsonb ->> 'external_id') COLLATE "C"),
        (COALESCE(properties::jsonb ->> 'channel_kind', '') COLLATE "C"),
        (COALESCE(properties::jsonb ->> 'channel_slug', '') COLLATE "C")
    )
    WHERE deleted_at IS NULL
      AND properties IS NOT NULL
      AND (properties::jsonb ->> 'external_id') IS NOT NULL
      AND (properties::jsonb ->> 'external_id') <> '';

CREATE OR REPLACE FUNCTION {schema}.entities_version_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF current_setting('khive.import_versions', true) = 'on'
           AND pg_has_role(
               current_user,
               (SELECT relowner FROM pg_catalog.pg_class WHERE oid = TG_RELID),
               'MEMBER'
           ) THEN
            IF NEW.version IS NULL OR NEW.version < 1 THEN
                RAISE EXCEPTION 'entity insert version must be at least 1';
            END IF;
        ELSIF NEW.version IS DISTINCT FROM 1 THEN
            RAISE EXCEPTION 'entity insert version must be 1';
        END IF;
    ELSIF OLD.version = 9223372036854775807 THEN
        RAISE EXCEPTION 'entity update version must advance by exactly one';
    ELSIF NEW.version IS DISTINCT FROM OLD.version + 1 THEN
        RAISE EXCEPTION 'entity update version must advance by exactly one';
    END IF;
    RETURN NEW;
END;
$$;
