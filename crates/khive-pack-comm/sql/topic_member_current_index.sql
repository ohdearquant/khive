CREATE UNIQUE INDEX IF NOT EXISTS comm_topic_member_current
    ON comm_topic_member(topic_id, actor) WHERE left_at IS NULL
