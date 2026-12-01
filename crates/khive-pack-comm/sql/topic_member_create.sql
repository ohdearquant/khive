CREATE TABLE IF NOT EXISTS comm_topic_member (
    topic_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    joined_at INTEGER NOT NULL,
    joined_by TEXT NOT NULL,
    left_at INTEGER,
    left_by TEXT,
    last_post_number INTEGER NOT NULL DEFAULT 0 CHECK (last_post_number >= 0),
    seen_number INTEGER NOT NULL DEFAULT 0 CHECK (seen_number >= 0),
    CHECK ((left_at IS NULL) = (left_by IS NULL))
)
