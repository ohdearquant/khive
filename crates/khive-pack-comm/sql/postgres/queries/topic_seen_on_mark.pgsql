-- Postgres uses GREATEST and jsonb predicates in place of SQLite MAX(a, b) and json_extract/json_type.
UPDATE {schema}.comm_topic_member
SET seen_number = GREATEST(seen_number, ?3)
WHERE topic_id = ?2
  AND actor = ?4
  AND left_at IS NULL
  AND ?3 <= (SELECT last_number FROM {schema}.comm_topic WHERE id = ?2 AND namespace = ?5)
  AND EXISTS (
    SELECT 1
    FROM (
      SELECT CASE
        WHEN properties IS NOT NULL AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
        THEN properties::jsonb
      END AS props
      FROM {schema}.notes
      WHERE id = ?1
        AND namespace = ?5
        AND kind = 'message'
        AND deleted_at IS NULL
    ) AS candidate
    WHERE candidate.props IS NOT NULL
      AND (candidate.props -> 'read' IS NULL OR candidate.props -> 'read' IS DISTINCT FROM 'true'::jsonb)
      AND pg_catalog.jsonb_typeof(candidate.props -> 'direction') = 'string'
      AND (candidate.props ->> 'direction') = 'inbound'
      AND pg_catalog.jsonb_typeof(candidate.props -> 'to_actor') = 'string'
      AND (candidate.props ->> 'to_actor') = ?4
      AND pg_catalog.jsonb_typeof(candidate.props #> '{topic,id}') = 'string'
      AND (candidate.props #>> '{topic,id}') = ?2
      AND CASE
        WHEN pg_catalog.jsonb_typeof(candidate.props #> '{topic,number}') = 'number'
             AND pg_catalog.pg_input_is_valid(candidate.props #>> '{topic,number}', 'bigint')
        THEN (candidate.props #>> '{topic,number}')::bigint = ?3
        ELSE FALSE
      END
  )
