-- Per-atom retrieval weights and their weight-update audit log in Postgres form.

CREATE TABLE IF NOT EXISTS {schema}.atom_weights (
    namespace  TEXT COLLATE "C" NOT NULL,
    atom_id    TEXT COLLATE "C" NOT NULL,
    weight     DOUBLE PRECISION NOT NULL,
    updated_at BIGINT NOT NULL,
    version    BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (namespace, atom_id)
);

CREATE TABLE IF NOT EXISTS {schema}.weight_events (
    namespace    TEXT COLLATE "C" NOT NULL,
    atom_id      TEXT COLLATE "C" NOT NULL,
    delta        DOUBLE PRECISION NOT NULL,
    weight_after DOUBLE PRECISION NOT NULL,
    channel      TEXT COLLATE "C" NOT NULL,
    eta          DOUBLE PRECISION NOT NULL,
    event_id     TEXT COLLATE "C",
    context_id   TEXT COLLATE "C",
    ts           BIGINT NOT NULL
);
