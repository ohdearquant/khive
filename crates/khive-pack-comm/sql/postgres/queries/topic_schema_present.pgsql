-- Postgres inspects pg_catalog.pg_class for the store schema instead of sqlite_master.
SELECT count(*) AS present
FROM pg_catalog.pg_class
WHERE relnamespace = (
    SELECT typnamespace FROM pg_catalog.pg_type WHERE oid = pg_typeof(NULL::{schema}.notes)
)
  AND (
    (relkind IN ('r', 'p') AND relname IN ('comm_topic', 'comm_topic_member'))
    OR (relkind = 'i' AND relname = 'comm_topic_member_current')
  )
