SELECT id, slug, title, opened_by, opened_at, last_number, member_revision
FROM {schema}.comm_topic
WHERE namespace = ?1 AND slug = ?2
