CREATE TABLE IF NOT EXISTS operation_record_actors (
    operation_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (typeof(sequence) = 'integer' AND sequence > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    recorded_by TEXT NOT NULL CHECK (length(recorded_by) > 0),
    PRIMARY KEY (operation_id, sequence),
    FOREIGN KEY (operation_id, sequence) REFERENCES operation_records (operation_id, sequence)
);

CREATE TRIGGER IF NOT EXISTS operation_record_actors_no_replace
BEFORE INSERT ON operation_record_actors
WHEN EXISTS (SELECT 1 FROM operation_record_actors
    WHERE operation_id = NEW.operation_id AND sequence = NEW.sequence)
BEGIN
    SELECT RAISE(ABORT, 'operation record actors are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_record_actors_record
BEFORE INSERT ON operation_record_actors
WHEN NOT EXISTS (SELECT 1 FROM operation_records
    WHERE operation_id = NEW.operation_id AND sequence = NEW.sequence
        AND namespace = NEW.namespace)
BEGIN
    SELECT RAISE(ABORT, 'an operation record actor names a record in its namespace');
END;

CREATE TRIGGER IF NOT EXISTS operation_record_actors_no_update
BEFORE UPDATE ON operation_record_actors
BEGIN
    SELECT RAISE(ABORT, 'operation record actors are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_record_actors_no_delete
BEFORE DELETE ON operation_record_actors
BEGIN
    SELECT RAISE(ABORT, 'operation record actors are immutable');
END;
