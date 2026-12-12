CREATE TABLE IF NOT EXISTS operation_scoreboards (
    scoreboard_id TEXT PRIMARY KEY NOT NULL CHECK (length(scoreboard_id) > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    definition_id TEXT NOT NULL CHECK (length(definition_id) > 0),
    version INTEGER NOT NULL CHECK (typeof(version) = 'integer' AND version > 0),
    definition_digest TEXT NOT NULL CHECK (length(definition_digest) > 0),
    label TEXT NOT NULL CHECK (length(label) > 0),
    population_digest TEXT NOT NULL CHECK (length(population_digest) > 0),
    counts TEXT NOT NULL CHECK (length(counts) > 0),
    counts_digest TEXT NOT NULL CHECK (length(counts_digest) > 0),
    observed_at_us INTEGER NOT NULL CHECK (observed_at_us >= 0),
    recorded_by TEXT NOT NULL CHECK (length(recorded_by) > 0)
);

CREATE INDEX IF NOT EXISTS operation_scoreboards_by_type
    ON operation_scoreboards (namespace, definition_id, version);

CREATE TRIGGER IF NOT EXISTS operation_scoreboards_no_replace
BEFORE INSERT ON operation_scoreboards
WHEN EXISTS (SELECT 1 FROM operation_scoreboards WHERE scoreboard_id = NEW.scoreboard_id)
BEGIN
    SELECT RAISE(ABORT, 'operation scoreboards are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_scoreboards_no_update
BEFORE UPDATE ON operation_scoreboards
BEGIN
    SELECT RAISE(ABORT, 'operation scoreboards are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_scoreboards_no_delete
BEFORE DELETE ON operation_scoreboards
BEGIN
    SELECT RAISE(ABORT, 'operation scoreboards are immutable');
END;
