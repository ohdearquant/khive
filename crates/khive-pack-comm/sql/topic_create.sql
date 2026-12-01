CREATE TABLE IF NOT EXISTS comm_topic (
    id TEXT PRIMARY KEY NOT NULL,
    namespace TEXT NOT NULL,
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    opened_by TEXT NOT NULL,
    opened_at INTEGER NOT NULL,
    last_number INTEGER NOT NULL CHECK (last_number >= 1),
    member_revision INTEGER NOT NULL CHECK (member_revision >= 1),
    UNIQUE (namespace, slug)
)
