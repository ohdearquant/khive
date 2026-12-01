SELECT actor, joined_at, joined_by, last_post_number, seen_number
FROM comm_topic_member
WHERE topic_id = ?1 AND left_at IS NULL
ORDER BY joined_at, actor
