WITH matching AS MATERIALIZED (
    SELECT served_to_actor, accounting_profile_id, serve_attribution, served_at
    FROM brain_serve_ledger
    WHERE namespace = ?1
      AND consumer_kind = 'recall'
      AND served_at >= ?2 AND served_at < ?3
      AND (?4 IS NULL OR served_to_actor IN (SELECT value FROM json_each(?4)))
    LIMIT ?5
)
SELECT
    served_at / 86400000000 - (served_at % 86400000000 < 0) AS utc_day,
    served_to_actor,
    accounting_profile_id,
    serve_attribution,
    COUNT(*) AS served_targets
FROM matching
GROUP BY utc_day, served_to_actor, accounting_profile_id, serve_attribution
ORDER BY utc_day, served_to_actor, accounting_profile_id, serve_attribution
