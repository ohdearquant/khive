SELECT t.id AS id, t.slug AS slug, t.title AS title, t.last_number AS last_number,
       m.seen_number AS seen_number
FROM {schema}.comm_topic_member AS m
JOIN {schema}.comm_topic AS t ON t.id = m.topic_id
WHERE t.namespace = ?1 AND m.actor = ?2 AND m.left_at IS NULL
ORDER BY t.opened_at, t.id
