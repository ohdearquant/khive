-- Postgres drops SQLite's unary '+' index-suppression hints and qualifies the store schema.
SELECT /* columns */ FROM {schema}./* table */
WHERE /* column */ IN (/* placeholders */) AND namespace = ?1 AND deleted_at IS NULL
