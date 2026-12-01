CREATE TABLE IF NOT EXISTS comm_channel_topic (
    namespace TEXT NOT NULL,
    channel_kind TEXT NOT NULL CHECK (length(trim(channel_kind)) > 0),
    chat_id INTEGER NOT NULL,
    topic_slug TEXT NOT NULL CHECK (length(topic_slug) BETWEEN 1 AND 64),
    message_thread_id INTEGER NOT NULL CHECK (message_thread_id > 0),
    bound_by TEXT NOT NULL CHECK (length(trim(bound_by)) > 0),
    bound_at INTEGER NOT NULL,
    PRIMARY KEY (namespace, channel_kind, chat_id, topic_slug),
    UNIQUE (namespace, channel_kind, chat_id, message_thread_id)
)
