UPDATE {schema}.comm_topic_member
SET left_at = ?3, left_by = ?4
WHERE topic_id = ?1 AND actor = ?2 AND left_at IS NULL
