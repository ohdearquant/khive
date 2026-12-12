-- Single-writer project claim lease table (ADR-228).
--
-- One row per claimed project in this schema. All timestamps come from the
-- database clock (`clock_timestamp()`); write transactions lock the live row
-- `FOR KEY SHARE` so a new holder cannot supersede a claim while an in-flight
-- transaction is still open. Text columns carry COLLATE "C", as every text
-- column of the core schema does.

CREATE TABLE IF NOT EXISTS {schema}.khive_writer_claim (
    project      TEXT COLLATE "C" PRIMARY KEY,
    holder       TEXT COLLATE "C" NOT NULL,
    host         TEXT COLLATE "C" NOT NULL,
    claimed_at   TIMESTAMPTZ NOT NULL,
    heartbeat_at TIMESTAMPTZ NOT NULL,
    expires_at   TIMESTAMPTZ NOT NULL
);
