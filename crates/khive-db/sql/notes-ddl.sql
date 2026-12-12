-- Notes table and supporting indexes.
-- Applied idempotently by StorageBackend::notes_for_namespace on every store access.
-- Cheap on every call (CREATE ... IF NOT EXISTS is a catalog lookup, not a
-- table scan) -- unlike the notes_seq repair, which is gated separately
-- (see `stores/note.rs::repair_notes_seq` and `StorageBackend::notes_for_namespace`).

CREATE TABLE IF NOT EXISTS notes (
    id           TEXT PRIMARY KEY,
    namespace    TEXT NOT NULL,
    kind         TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'active',
    name         TEXT,
    content      TEXT NOT NULL DEFAULT '',
    salience     REAL,
    decay_factor REAL,
    expires_at   INTEGER,
    properties   TEXT,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    deleted_at   INTEGER,
    key          TEXT,
    version      INTEGER NOT NULL DEFAULT 1,
    strict_due_key BLOB,
    due_source   TEXT
);

CREATE TRIGGER IF NOT EXISTS bump_note_version
AFTER UPDATE ON notes
WHEN NEW.version = OLD.version
BEGIN
    UPDATE notes SET version = OLD.version + 1 WHERE id = NEW.id;
END;

CREATE INDEX IF NOT EXISTS idx_notes_namespace ON notes(namespace);
CREATE INDEX IF NOT EXISTS idx_notes_kind ON notes(namespace, kind);
CREATE INDEX IF NOT EXISTS idx_notes_created ON notes(created_at DESC);

-- ADR-186: serve live note pages in their stable creation order.
CREATE INDEX IF NOT EXISTS idx_notes_namespace_created
    ON notes(namespace, created_at DESC, id ASC)
    WHERE deleted_at IS NULL;

-- Fresh/direct-store counterpart of migration 028 (ADR-179).
CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_namespace_kind_key
    ON notes(namespace, kind, key)
    WHERE key IS NOT NULL AND deleted_at IS NULL;

-- Full recipient index for read/all inbox listings (migration V33). Create it
-- before the same-key unread partial index to preserve unread plan selection.
CREATE INDEX IF NOT EXISTS idx_notes_message_recipient_direction
    ON notes(namespace, kind,
             ifnull(json_extract(properties, '$.to_actor'), ''),
             json_extract(properties, '$.direction'),
             created_at DESC, id ASC)
    WHERE deleted_at IS NULL;

-- Partial index for the unread-message probe (comm unread badge + inbox
-- unread listing/count projection). Its WHERE clause is the exact predicate the
-- JsonTypeNeMissing filter op generates (with the json_type value inlined
-- as a literal -- a bound parameter cannot prove implication at plan time),
-- its third key column is the exact `ifnull(...)` expression the
-- EqOrMissingIndexed filter op generates for the recipient, and its fourth key
-- column is the message direction, so the planner serves unread scans from
-- only the caller's own unread INBOUND rows. Generic EqOrMissing remains
-- available for legacy recipient-less visibility: work is proportional to
-- the unread inbound set, never to other actors' backlog, never to total
-- mailbox size, and never to the recipient's own outbound send history
-- (every comm.send leaves a durable outbound copy addressed to the recipient
-- that is never marked read). The superseded recipient-blind and
-- direction-blind shapes are dropped by name (a no-op once gone).
DROP INDEX IF EXISTS idx_notes_unread_probe;
DROP INDEX IF EXISTS idx_notes_unread_probe_recipient;
CREATE INDEX IF NOT EXISTS idx_notes_unread_probe_recipient_direction
    ON notes(namespace, kind,
             ifnull(json_extract(properties, '$.to_actor'), ''),
             json_extract(properties, '$.direction'),
             created_at DESC, id ASC)
    WHERE (json_type(properties, '$.read') IS NULL
           OR json_type(properties, '$.read') != 'true')
      AND deleted_at IS NULL;

-- Fresh-store counterpart of V35: typed exact delegated unread recipients.
CREATE INDEX IF NOT EXISTS idx_notes_unread_probe_recipient_type_direction
    ON notes(namespace, kind,
             json_type(properties, '$.to_actor'),
             ifnull(json_extract(properties, '$.to_actor'), ''),
             json_extract(properties, '$.direction'),
             created_at DESC, id ASC)
    WHERE (json_type(properties, '$.read') IS NULL
           OR json_type(properties, '$.read') != 'true')
      AND deleted_at IS NULL;

-- Forced comm reads need the migration 052 indexes on direct stores and repair.
CREATE INDEX IF NOT EXISTS idx_comm_message_thread ON notes(namespace, kind, json_extract(properties, '$.thread_id'), created_at DESC) WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_comm_message_to_actor ON notes(namespace, kind, json_extract(properties, '$.to_actor'), json_extract(properties, '$.direction'), json_extract(properties, '$.read'), created_at DESC) WHERE deleted_at IS NULL;

-- Hot property-path indexes for GTD task listing (status/assignee) -- see
-- sql/027-notes-hot-property-indexes.sql for the full rationale, the note
-- that each key expression must match its `FilterOp`'s compiled SQL
-- byte-for-byte, and why a similarly-shaped comm recipient/direction index
-- was dropped from this change.
CREATE INDEX IF NOT EXISTS idx_notes_task_status
    ON notes(namespace, kind,
             json_extract(properties, '$.status'),
             created_at DESC, id ASC)
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_notes_task_assignee
    ON notes(namespace, kind,
             json_extract(properties, '$.assignee'),
             created_at DESC, id ASC)
    WHERE deleted_at IS NULL;

-- Durable, non-reusing sequence for notes (khive #827). Kept in sync with
-- `sql/007-notes-seq.sql` (the versioned-migration copy) — see that file for
-- the full rationale. Duplicated here, belt-and-suspenders style, because
-- this DDL is applied lazily on every `notes_for_namespace` call, independent
-- of whether `run_migrations` has run against this connection.
CREATE TABLE IF NOT EXISTS notes_seq (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    note_id TEXT NOT NULL UNIQUE
);

CREATE INDEX IF NOT EXISTS idx_notes_seq_note_id ON notes_seq(note_id);

-- Migration V13 adds this trigger to migrated databases. Keep the idempotent
-- mirror here so a fresh/direct store built from NOTES_DDL also assigns every
-- new note its immutable list sequence atomically. The existing explicit
-- `assign_note_seq` calls remain harmless INSERT OR IGNORE safeguards.
CREATE TRIGGER IF NOT EXISTS assign_note_list_seq
AFTER INSERT ON notes
BEGIN
    -- Explicit UPSERT keeps the ledger immutable even when an outer caller
    -- uses `INSERT OR REPLACE` (which overrides legacy trigger OR policies).
    INSERT INTO notes_seq (note_id) VALUES (NEW.id)
    ON CONFLICT(note_id) DO NOTHING;
END;

-- The notes_seq anti-join repair (khive #827) used to run here, on
-- every `notes_for_namespace` call. On a large, already-repaired ledger that
-- is a full `notes` scan plus a temp B-tree for the ORDER BY on every single
-- store acquisition, serializing every caller behind the writer mutex for no
-- benefit once the ledger has nothing left to repair (khive #827).
-- The repair itself now lives in `stores/note.rs::repair_notes_seq` (still
-- sourced from `sql/008-notes-seq-repair.sql`, same anti-join) and is invoked
-- by `StorageBackend::notes_for_namespace`, gated to run at most once per
-- backend/pool for the process's lifetime via an atomic counter on
-- `StorageBackend`.

-- Fresh/direct-store counterparts of migration 072.
CREATE INDEX IF NOT EXISTS idx_memory_census_live
ON notes(namespace, id)
WHERE kind = 'memory' AND deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_memory_census_targets
ON notes(id)
WHERE kind = 'memory';
