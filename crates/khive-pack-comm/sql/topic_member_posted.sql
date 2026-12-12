UPDATE {schema}.comm_topic_member
SET last_post_number = ?3
WHERE topic_id = ?1 AND actor = ?2 AND left_at IS NULL
