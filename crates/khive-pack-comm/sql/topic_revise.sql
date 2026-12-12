UPDATE {schema}.comm_topic
SET member_revision = member_revision + 1
WHERE id = ?1 AND member_revision = ?2
