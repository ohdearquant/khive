SELECT topic_slug, bound_by
FROM {schema}.comm_channel_topic
WHERE namespace = ?1 AND channel_kind = ?2 AND chat_id = ?3 AND message_thread_id = ?4
