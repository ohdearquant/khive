INSERT INTO {schema}.comm_topic_member
    (topic_id, actor, joined_at, joined_by, last_post_number, seen_number)
VALUES (?1, ?2, ?3, ?4, ?5, 0)
