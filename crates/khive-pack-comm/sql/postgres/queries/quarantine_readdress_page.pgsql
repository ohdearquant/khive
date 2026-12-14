-- Postgres decodes properties as jsonb only when they parse, and compares and orders text with C collation to match SQLite.
SELECT id, to_actor
FROM (
    SELECT
        decoded.id,
        (decoded.props ->> 'to_actor') COLLATE "C" AS to_actor
    FROM (
        SELECT
            notes.id,
            CASE
                WHEN notes.properties IS NOT NULL
                     AND pg_catalog.pg_input_is_valid(notes.properties, 'jsonb')
                THEN notes.properties::jsonb
            END AS props
        FROM {schema}.notes AS notes
        WHERE notes.id > ?1
          AND notes.namespace = ?4
          AND notes.kind = 'message'
          AND notes.deleted_at IS NULL
    ) AS decoded
    WHERE decoded.props IS NOT NULL
      AND (decoded.props -> 'quarantined' = '"true"'::jsonb
           OR decoded.props -> 'quarantined' = 'true'::jsonb)
      AND pg_catalog.jsonb_typeof(decoded.props -> 'to_actor') = 'string'
) AS candidates
WHERE to_actor <> ?2
ORDER BY id
LIMIT ?3
