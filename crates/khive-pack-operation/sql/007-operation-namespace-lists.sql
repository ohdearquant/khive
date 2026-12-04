CREATE TABLE IF NOT EXISTS operation_namespace_lists (
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    list TEXT NOT NULL CHECK (list IN ('goal_list', 'word_list')),
    version INTEGER NOT NULL CHECK (typeof(version) = 'integer' AND version > 0),
    digest TEXT NOT NULL CHECK (length(digest) > 0),
    list_bytes BLOB NOT NULL CHECK (typeof(list_bytes) = 'blob'),
    source_bytes TEXT NOT NULL CHECK (typeof(source_bytes) = 'text'),
    created_at_us INTEGER NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (namespace, list, version)
);

CREATE TRIGGER IF NOT EXISTS operation_namespace_lists_no_replace
BEFORE INSERT ON operation_namespace_lists
WHEN EXISTS (SELECT 1 FROM operation_namespace_lists
    WHERE namespace = NEW.namespace AND list = NEW.list AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'operation namespace lists are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_namespace_lists_no_update
BEFORE UPDATE ON operation_namespace_lists
BEGIN
    SELECT RAISE(ABORT, 'operation namespace lists are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_namespace_lists_no_delete
BEFORE DELETE ON operation_namespace_lists
BEGIN
    SELECT RAISE(ABORT, 'operation namespace lists are immutable');
END;
