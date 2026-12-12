-- Postgres uses GREATEST for two-argument scalar maximum in place of SQLite MAX(a, b).
UPDATE {schema}.comm_topic_member
SET seen_number = GREATEST(seen_number, ?3)
WHERE topic_id = ?1 AND actor = ?2 AND left_at IS NULL
