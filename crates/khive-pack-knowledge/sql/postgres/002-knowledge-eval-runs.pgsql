-- Retrieval-evaluation run summaries for the knowledge pack in Postgres form.

CREATE TABLE IF NOT EXISTS {schema}.knowledge_eval_runs (
    id             TEXT COLLATE "C" PRIMARY KEY,
    namespace      TEXT COLLATE "C" NOT NULL,
    run_at         BIGINT NOT NULL,
    query_set      TEXT NOT NULL,
    total_queries  BIGINT NOT NULL,
    precision_at_5 DOUBLE PRECISION NOT NULL,
    recall_at_5    DOUBLE PRECISION NOT NULL,
    mrr            DOUBLE PRECISION NOT NULL,
    notes          TEXT
);

CREATE INDEX IF NOT EXISTS idx_knowledge_eval_runs_ns_run_at
    ON {schema}.knowledge_eval_runs (namespace, run_at DESC);
