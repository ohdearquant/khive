-- One row per one-time comm maintenance step a store has completed. The table
-- holds one step today, quarantine_readdress, and its CHECK admits only that
-- one; the migration that adds the next step widens the constraint.
--
-- Text columns compared byte by byte use COLLATE "C" to match SQLite's BINARY
-- collation. Integer columns are BIGINT.

CREATE TABLE IF NOT EXISTS {schema}.comm_maintenance (
    step         TEXT COLLATE "C" NOT NULL PRIMARY KEY CHECK (step = 'quarantine_readdress'),
    actor        TEXT COLLATE "C" NOT NULL CHECK (length(trim(actor)) > 0),
    completed_at BIGINT NOT NULL
);
