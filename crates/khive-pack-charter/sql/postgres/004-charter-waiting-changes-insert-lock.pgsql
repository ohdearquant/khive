-- Serialize inserts into the charter waiting change log (ADR-228).
--
-- commit_order is an identity column, so two transactions can take orders
-- out of commit order: a reader that saw the later order first would skip
-- the earlier row once it commits. Each inserting statement takes one
-- transaction-scoped advisory lock first, so inserts commit in the order
-- their commit_order values were taken.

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
