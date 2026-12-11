-- Bindings between a comm topic slug and a transport thread in one chat.

CREATE TABLE IF NOT EXISTS {schema}.comm_channel_topic (
    namespace         TEXT COLLATE "C" NOT NULL,
    channel_kind      TEXT COLLATE "C" NOT NULL CHECK (length(trim(channel_kind)) > 0),
    chat_id           BIGINT NOT NULL,
    topic_slug        TEXT COLLATE "C" NOT NULL CHECK (length(topic_slug) BETWEEN 1 AND 64),
    message_thread_id BIGINT NOT NULL CHECK (message_thread_id > 0),
    bound_by          TEXT COLLATE "C" NOT NULL CHECK (length(trim(bound_by)) > 0),
    bound_at          BIGINT NOT NULL,
    PRIMARY KEY (namespace, channel_kind, chat_id, topic_slug),
    UNIQUE (namespace, channel_kind, chat_id, message_thread_id)
);
