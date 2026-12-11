INSERT INTO {schema}.operation_scoreboards
    (scoreboard_id, namespace, definition_id, version, definition_digest, label,
     population_digest, counts, counts_digest, observed_at_us, recorded_by)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
