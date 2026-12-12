UPDATE {schema}.comm_topic
SET last_number = last_number + 1
WHERE id = ?1 AND last_number = ?2 AND member_revision = ?3
