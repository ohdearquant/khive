-- Slot decisions and versioned namespace lists (source orders, goal/word lists,
-- and approver lists). Every table is append-only and refuses replacement,
-- update, deletion, and truncation by trigger.

CREATE TABLE IF NOT EXISTS {schema}.operation_slot_decisions (
    namespace     TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    decision_id   TEXT COLLATE "C" NOT NULL CHECK (length(decision_id) > 0),
    definition_id TEXT COLLATE "C" NOT NULL CHECK (length(definition_id) > 0),
    form_id       TEXT COLLATE "C" NOT NULL CHECK (length(form_id) > 0),
    subject_ids   TEXT NOT NULL CHECK (
        CASE
            WHEN subject_ids IS JSON ARRAY THEN json_array_length(subject_ids::json) > 0
            ELSE FALSE
        END
    ),
    type_version  BIGINT NOT NULL CHECK (type_version > 0),
    form_revision TEXT COLLATE "C" NOT NULL CHECK (length(form_revision) > 0),
    slot          TEXT COLLATE "C" CHECK (slot IS NULL OR length(slot) > 0),
    reason        TEXT NOT NULL CHECK (length(reason) > 0),
    decided_by    TEXT COLLATE "C" NOT NULL CHECK (length(decided_by) > 0),
    decided_at_us BIGINT NOT NULL CHECK (decided_at_us >= 0),
    supersedes    TEXT NOT NULL CHECK (supersedes IS JSON ARRAY),
    PRIMARY KEY (namespace, decision_id)
);

CREATE OR REPLACE FUNCTION {schema}.operation_slot_decisions_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_slot_decisions
        WHERE namespace = NEW.namespace
          AND decision_id = NEW.decision_id
    ) THEN
        RAISE EXCEPTION 'operation slot decisions are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_slot_decisions_no_replace
BEFORE INSERT ON {schema}.operation_slot_decisions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_slot_decisions_no_replace();

CREATE OR REPLACE TRIGGER operation_slot_decisions_no_update
BEFORE UPDATE ON {schema}.operation_slot_decisions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation slot decisions are immutable');

CREATE OR REPLACE TRIGGER operation_slot_decisions_no_delete
BEFORE DELETE ON {schema}.operation_slot_decisions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation slot decisions are immutable');

CREATE OR REPLACE TRIGGER operation_slot_decisions_no_truncate
BEFORE TRUNCATE ON {schema}.operation_slot_decisions
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_slot_decisions is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_source_orders (
    namespace     TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    version       BIGINT NOT NULL CHECK (version > 0),
    digest        TEXT COLLATE "C" NOT NULL CHECK (length(digest) > 0),
    order_bytes   BYTEA NOT NULL,
    source_bytes  TEXT NOT NULL,
    created_at_us BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (namespace, version)
);

CREATE OR REPLACE FUNCTION {schema}.operation_source_orders_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_source_orders
        WHERE namespace = NEW.namespace
          AND version = NEW.version
    ) THEN
        RAISE EXCEPTION 'operation source orders are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_source_orders_no_replace
BEFORE INSERT ON {schema}.operation_source_orders
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_source_orders_no_replace();

CREATE OR REPLACE TRIGGER operation_source_orders_no_update
BEFORE UPDATE ON {schema}.operation_source_orders
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation source orders are immutable');

CREATE OR REPLACE TRIGGER operation_source_orders_no_delete
BEFORE DELETE ON {schema}.operation_source_orders
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation source orders are immutable');

CREATE OR REPLACE TRIGGER operation_source_orders_no_truncate
BEFORE TRUNCATE ON {schema}.operation_source_orders
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_source_orders is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_namespace_lists (
    namespace     TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    list          TEXT COLLATE "C" NOT NULL CHECK (list IN ('goal_list', 'word_list')),
    version       BIGINT NOT NULL CHECK (version > 0),
    digest        TEXT COLLATE "C" NOT NULL CHECK (length(digest) > 0),
    list_bytes    BYTEA NOT NULL,
    source_bytes  TEXT NOT NULL,
    created_at_us BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (namespace, list, version)
);

CREATE OR REPLACE FUNCTION {schema}.operation_namespace_lists_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_namespace_lists
        WHERE namespace = NEW.namespace
          AND list = NEW.list
          AND version = NEW.version
    ) THEN
        RAISE EXCEPTION 'operation namespace lists are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_namespace_lists_no_replace
BEFORE INSERT ON {schema}.operation_namespace_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_namespace_lists_no_replace();

CREATE OR REPLACE TRIGGER operation_namespace_lists_no_update
BEFORE UPDATE ON {schema}.operation_namespace_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation namespace lists are immutable');

CREATE OR REPLACE TRIGGER operation_namespace_lists_no_delete
BEFORE DELETE ON {schema}.operation_namespace_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation namespace lists are immutable');

CREATE OR REPLACE TRIGGER operation_namespace_lists_no_truncate
BEFORE TRUNCATE ON {schema}.operation_namespace_lists
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_namespace_lists is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_approver_lists (
    namespace     TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    version       BIGINT NOT NULL CHECK (version > 0),
    digest        TEXT COLLATE "C" NOT NULL CHECK (length(digest) > 0),
    list_bytes    BYTEA NOT NULL,
    source_bytes  TEXT NOT NULL,
    created_at_us BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (namespace, version)
);

CREATE OR REPLACE FUNCTION {schema}.operation_approver_lists_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_approver_lists
        WHERE namespace = NEW.namespace
          AND version = NEW.version
    ) THEN
        RAISE EXCEPTION 'operation approver lists are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_approver_lists_no_replace
BEFORE INSERT ON {schema}.operation_approver_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_approver_lists_no_replace();

CREATE OR REPLACE TRIGGER operation_approver_lists_no_update
BEFORE UPDATE ON {schema}.operation_approver_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation approver lists are immutable');

CREATE OR REPLACE TRIGGER operation_approver_lists_no_delete
BEFORE DELETE ON {schema}.operation_approver_lists
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation approver lists are immutable');

CREATE OR REPLACE TRIGGER operation_approver_lists_no_truncate
BEFORE TRUNCATE ON {schema}.operation_approver_lists
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_approver_lists is immutable and cannot be truncated');
