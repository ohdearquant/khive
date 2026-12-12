-- Durable channel poll progress cursor for the comm pack.
--
-- Text columns compared byte by byte use COLLATE "C" to match SQLite's BINARY
-- collation. Integer columns are BIGINT.

CREATE TABLE IF NOT EXISTS {schema}.comm_channel_cursor (
    channel_kind TEXT COLLATE "C" NOT NULL CHECK (length(trim(channel_kind)) > 0),
    channel_slug TEXT COLLATE "C" NOT NULL CHECK (length(trim(channel_slug)) > 0),
    source       TEXT COLLATE "C" NOT NULL CHECK (length(trim(source)) > 0),
    generation   BIGINT NOT NULL CHECK (generation > 0),
    high_water   BIGINT CHECK (high_water IS NULL OR high_water > 0),
    updated_at   BIGINT NOT NULL,
    PRIMARY KEY (channel_kind, channel_slug)
);
