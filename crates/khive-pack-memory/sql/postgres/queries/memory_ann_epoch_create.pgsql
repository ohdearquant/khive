-- Postgres uses BIGINT columns and schema qualification to match 001-memory-ann-epoch.pgsql.
CREATE TABLE IF NOT EXISTS {schema}.memory_ann_epoch (
    id    BIGINT PRIMARY KEY CHECK (id = 1),
    epoch BIGINT NOT NULL DEFAULT 0
)
