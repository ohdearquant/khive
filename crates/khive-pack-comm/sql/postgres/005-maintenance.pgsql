-- One row per one-time comm maintenance step a store has completed in one
-- namespace. The table
-- holds one step today, quarantine_readdress, and its CHECK admits only that
-- one; the migration that adds the next step widens the constraint.
--
-- Text columns compared byte by byte use COLLATE "C" to match SQLite's BINARY
-- collation. Integer columns are BIGINT.

CREATE TABLE IF NOT EXISTS {schema}.comm_maintenance (
    step         TEXT COLLATE "C" NOT NULL CHECK (step = 'quarantine_readdress'),
    namespace    TEXT COLLATE "C" NOT NULL CHECK (length(trim(namespace)) > 0),
    actor        TEXT COLLATE "C" NOT NULL CHECK (length(trim(actor)) > 0),
    completed_at BIGINT NOT NULL,
    PRIMARY KEY (step, namespace)
);
