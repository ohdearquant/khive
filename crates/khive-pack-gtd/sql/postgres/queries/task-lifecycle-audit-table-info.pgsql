-- Postgres has no PRAGMA table_info; inspect live columns of the schema-qualified gtd_lifecycle_audit table via pg_attribute and its composite type.
SELECT a.attname::text AS name
FROM pg_catalog.pg_attribute AS a
JOIN pg_catalog.pg_class AS c ON c.oid = a.attrelid
WHERE c.reltype = pg_catalog.pg_typeof(NULL::{schema}.gtd_lifecycle_audit)
  AND a.attnum > 0
  AND NOT a.attisdropped
ORDER BY a.attnum
