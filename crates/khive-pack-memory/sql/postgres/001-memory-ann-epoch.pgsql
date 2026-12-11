-- Pack-owned durable ANN corpus epoch table (memory pack, ADR-228 R10).
--
-- Singleton row (id = 1) incremented when an external reindex invalidates
-- persisted ANN snapshots so warm daemons observe the bump and schedule a
-- rebuild.

CREATE TABLE IF NOT EXISTS {schema}.memory_ann_epoch (
    id    BIGINT PRIMARY KEY CHECK (id = 1),
    epoch BIGINT NOT NULL DEFAULT 0
);
