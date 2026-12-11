-- Single-writer project claim lease table (ADR-228).
--
-- One row per claimed project in this schema. All timestamps come from the
-- database clock (`clock_timestamp()`); write transactions lock the live row
-- `FOR SHARE` so a new holder cannot supersede a claim while an in-flight
-- transaction is still open.

CREATE TABLE IF NOT EXISTS {schema}.khive_writer_claim (
    project      TEXT PRIMARY KEY,
    holder       TEXT NOT NULL,
    host         TEXT NOT NULL,
    claimed_at   TIMESTAMPTZ NOT NULL,
    heartbeat_at TIMESTAMPTZ NOT NULL,
    expires_at   TIMESTAMPTZ NOT NULL
);
