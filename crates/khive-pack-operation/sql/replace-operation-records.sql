-- Rebuilds operation_records with the kind check of 003-operation-records.sql, and
-- operation_record_actors, whose rows reference it (ADR-028 Amendment A7). Each table is created
-- under another name exactly as its own statement creates it, filled, and renamed into place. The
-- pack's schema plan then recreates the triggers and the index that went with the old tables.
CREATE TABLE operation_records_replacement (
    operation_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (typeof(sequence) = 'integer' AND sequence > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    kind TEXT NOT NULL CHECK (kind IN
        ('binding', 'document', 'fact', 'act', 'observation', 'variant', 'typing', 'goal')),
    caller_key TEXT NOT NULL CHECK (length(caller_key) > 0),
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) > 0),
    payload_bytes BLOB NOT NULL CHECK (typeof(payload_bytes) = 'blob'),
    observed_at_us INTEGER NOT NULL CHECK (observed_at_us >= 0),
    recorded_at_us INTEGER NOT NULL CHECK (recorded_at_us >= 0),
    supersedes_sequence INTEGER CHECK (supersedes_sequence > 0 AND supersedes_sequence < sequence),
    PRIMARY KEY (operation_id, sequence),
    UNIQUE (operation_id, caller_key),
    FOREIGN KEY (operation_id) REFERENCES operations (operation_id),
    FOREIGN KEY (operation_id, supersedes_sequence)
        REFERENCES operation_records_replacement (operation_id, sequence)
);

INSERT INTO operation_records_replacement (operation_id, sequence, namespace, kind, caller_key,
    payload_digest, payload_bytes, observed_at_us, recorded_at_us, supersedes_sequence)
SELECT operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes,
    observed_at_us, recorded_at_us, supersedes_sequence
FROM operation_records
ORDER BY operation_id, sequence;

CREATE TABLE operation_record_actors_replacement (
    operation_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (typeof(sequence) = 'integer' AND sequence > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    recorded_by TEXT NOT NULL CHECK (length(recorded_by) > 0),
    PRIMARY KEY (operation_id, sequence),
    FOREIGN KEY (operation_id, sequence) REFERENCES operation_records_replacement (operation_id, sequence)
);

INSERT INTO operation_record_actors_replacement (operation_id, sequence, namespace, recorded_by)
SELECT operation_id, sequence, namespace, recorded_by
FROM operation_record_actors
ORDER BY operation_id, sequence;

DROP TABLE operation_record_actors;
DROP TABLE operation_records;
ALTER TABLE operation_records_replacement RENAME TO operation_records;
ALTER TABLE operation_record_actors_replacement RENAME TO operation_record_actors;
