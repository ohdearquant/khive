-- Postgres uses ON CONFLICT DO NOTHING in place of SQLite INSERT OR IGNORE.
INSERT INTO {schema}.comm_channel_topic (
    namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT DO NOTHING
