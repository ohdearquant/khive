SELECT message_thread_id
FROM {schema}.comm_channel_topic
WHERE namespace = ?1 AND channel_kind = ?2 AND chat_id = ?3 AND topic_slug = ?4
