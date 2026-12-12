-- Postgres reads the notes_seq identity sequence high-water mark from pg_catalog instead of sqlite_sequence.
SELECT GREATEST(
    COALESCE(
        (
            SELECT CASE
                WHEN pg_catalog.has_sequence_privilege(seq_cls.oid, 'SELECT,USAGE')
                THEN pg_catalog.pg_sequence_last_value(seq_cls.oid)
            END
            FROM pg_catalog.pg_depend AS d
            JOIN pg_catalog.pg_class AS seq_cls
              ON seq_cls.oid = d.objid
             AND seq_cls.relkind = 'S'
            WHERE d.refobjid = (
                SELECT typrelid
                FROM pg_catalog.pg_type
                WHERE oid = pg_typeof(NULL::{schema}.notes_seq)
            )
              AND d.deptype IN ('a', 'i')
            LIMIT 1
        ),
        0
    ),
    COALESCE((SELECT MAX(seq) FROM {schema}.notes_seq), 0)
) AS seq
