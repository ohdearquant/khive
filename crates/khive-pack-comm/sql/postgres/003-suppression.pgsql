-- Email suppression list and remote one-click suppression mirror state.

CREATE TABLE IF NOT EXISTS {schema}.comm_suppression (
    id         TEXT COLLATE "C" PRIMARY KEY CHECK (length(id) = 36),
    scope      TEXT COLLATE "C" NOT NULL CHECK (scope IN ('outbound', 'inbound')),
    kind       TEXT COLLATE "C" NOT NULL CHECK (kind IN ('address', 'domain', 'recipient_key')),
    value      TEXT COLLATE "C" NOT NULL CHECK (length(value) > 0),
    source     TEXT COLLATE "C" NOT NULL CHECK (source IN ('operator', 'mailto_token', 'one_click', 'reply_stop')),
    created_by TEXT COLLATE "C" NOT NULL,
    created_at BIGINT NOT NULL,
    reason     TEXT NOT NULL,
    UNIQUE (scope, kind, value, source)
);

CREATE TABLE IF NOT EXISTS {schema}.comm_suppression_mirror (
    mirror       TEXT COLLATE "C" PRIMARY KEY CHECK (mirror = 'one_click'),
    refreshed_at BIGINT NOT NULL,
    remote_as_of TEXT COLLATE "C" NOT NULL CHECK (length(remote_as_of) > 0),
    remote_count BIGINT NOT NULL CHECK (remote_count >= 0)
);
