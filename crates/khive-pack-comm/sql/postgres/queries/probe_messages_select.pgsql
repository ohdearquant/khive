-- Postgres drops SQLite INDEXED BY hints, uses NOT MATERIALIZED jsonb decoding so new_rows drives from notes_seq_pkey, and casts nullable ?3 to bigint.
WITH
decoded_notes AS NOT MATERIALIZED (
    SELECT
        notes.id,
        notes.namespace,
        notes.created_at,
        CASE
            WHEN notes.properties IS NOT NULL
                 AND pg_catalog.pg_input_is_valid(notes.properties, 'jsonb')
            THEN notes.properties::jsonb
        END AS props
    FROM {schema}.notes AS notes
    WHERE notes.namespace = ?1
      AND notes.kind = 'message'
      AND notes.deleted_at IS NULL
),
stats AS (
    SELECT COUNT(*) AS stale_unread_count
    FROM (
        SELECT 1
        FROM decoded_notes AS n
        WHERE n.props IS NOT NULL
          AND pg_catalog.jsonb_typeof(n.props -> 'to_actor') = 'string'
          AND COALESCE(n.props ->> 'to_actor', '') = ?2
          AND pg_catalog.jsonb_typeof(n.props -> 'direction') = 'string'
          AND (n.props ->> 'direction') = 'inbound'
          AND (n.props -> 'read' IS NULL OR n.props -> 'read' IS DISTINCT FROM 'true'::jsonb)
          AND n.created_at < ?4
        LIMIT 1000
    ) AS stale_unread_rows
),
new_rows AS (
    SELECT
        notes_seq.seq AS cursor_us,
        n.id,
        n.created_at AS created_at_us,
        COALESCE(n.props ->> 'from_actor', n.namespace) AS from_actor,
        CASE
            WHEN pg_catalog.jsonb_typeof(n.props -> 'subject') = 'string'
            THEN n.props ->> 'subject'
        END AS subject
    FROM decoded_notes AS n
    JOIN {schema}.notes_seq AS notes_seq ON notes_seq.note_id = n.id
    WHERE n.props IS NOT NULL
      AND pg_catalog.jsonb_typeof(n.props -> 'to_actor') = 'string'
      AND (n.props ->> 'to_actor') = ?2
      AND pg_catalog.jsonb_typeof(n.props -> 'direction') = 'string'
      AND (n.props ->> 'direction') = 'inbound'
      AND (?3::bigint IS NULL OR notes_seq.seq > ?3::bigint)
    ORDER BY notes_seq.seq ASC
    LIMIT 100
)
SELECT
    new_rows.cursor_us,
    stats.stale_unread_count,
    new_rows.id,
    new_rows.created_at_us,
    new_rows.from_actor,
    new_rows.subject
FROM stats
LEFT JOIN new_rows ON TRUE
ORDER BY new_rows.created_at_us ASC, new_rows.cursor_us ASC
