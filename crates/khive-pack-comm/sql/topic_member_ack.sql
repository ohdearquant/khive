UPDATE comm_topic_member
SET seen_number = MAX(seen_number, ?3)
WHERE topic_id = ?1 AND actor = ?2 AND left_at IS NULL
