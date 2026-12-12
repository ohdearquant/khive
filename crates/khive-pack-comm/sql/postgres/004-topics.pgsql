-- Forum topics and actor memberships for the comm pack.

CREATE TABLE IF NOT EXISTS {schema}.comm_topic (
    id              TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    namespace       TEXT COLLATE "C" NOT NULL,
    slug            TEXT COLLATE "C" NOT NULL,
    title           TEXT NOT NULL,
    opened_by       TEXT COLLATE "C" NOT NULL,
    opened_at       BIGINT NOT NULL,
    last_number     BIGINT NOT NULL CHECK (last_number >= 1),
    member_revision BIGINT NOT NULL CHECK (member_revision >= 1),
    UNIQUE (namespace, slug)
);

CREATE TABLE IF NOT EXISTS {schema}.comm_topic_member (
    topic_id         TEXT COLLATE "C" NOT NULL,
    actor            TEXT COLLATE "C" NOT NULL,
    joined_at        BIGINT NOT NULL,
    joined_by        TEXT COLLATE "C" NOT NULL,
    left_at          BIGINT,
    left_by          TEXT COLLATE "C",
    last_post_number BIGINT NOT NULL DEFAULT 0 CHECK (last_post_number >= 0),
    seen_number      BIGINT NOT NULL DEFAULT 0 CHECK (seen_number >= 0),
    CHECK ((left_at IS NULL) = (left_by IS NULL))
);

CREATE UNIQUE INDEX IF NOT EXISTS comm_topic_member_current
    ON {schema}.comm_topic_member (topic_id, actor)
    WHERE left_at IS NULL;
