-- Postgres rewrites the jsonb text form and checks the row it updates again inside a CASE, so a row that changed since the page was read is left alone and an unparsable row is never cast.
UPDATE {schema}.notes AS notes
SET properties = pg_catalog.jsonb_set(
        pg_catalog.jsonb_set(
            notes.properties::jsonb,
            '{to_actor}',
            pg_catalog.to_jsonb(?2::text)
        ),
        '{quarantine_readdressed_from}',
        pg_catalog.to_jsonb(?3::text)
    )::text,
    updated_at = ?4
WHERE notes.id = ?1
  AND notes.namespace = ?5
  AND notes.kind = 'message'
  AND notes.deleted_at IS NULL
  AND CASE
        WHEN notes.properties IS NOT NULL
             AND pg_catalog.pg_input_is_valid(notes.properties, 'jsonb')
        THEN (notes.properties::jsonb -> 'quarantined' = '"true"'::jsonb
              OR notes.properties::jsonb -> 'quarantined' = 'true'::jsonb)
             AND pg_catalog.jsonb_typeof(notes.properties::jsonb -> 'to_actor') = 'string'
             AND (notes.properties::jsonb ->> 'to_actor') COLLATE "C" = ?3
        ELSE false
      END
