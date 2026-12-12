-- Postgres has no SQLite rowid; break equal run_at ties deterministically by id DESC.
SELECT run_at, precision_at_5, mrr FROM {schema}.knowledge_eval_runs
WHERE namespace = ?1 ORDER BY run_at DESC, id DESC LIMIT 1
