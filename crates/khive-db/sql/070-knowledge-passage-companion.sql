-- ADR-051 Amendment 4: an atom may have one staged generation alongside
-- the active one. Authored sections and the ordinary atom vector remain separate.
CREATE TABLE IF NOT EXISTS knowledge_passage_generations (
    generation   TEXT PRIMARY KEY NOT NULL,
    namespace    TEXT NOT NULL,
    atom_id      TEXT NOT NULL,
    model        TEXT NOT NULL,
    fingerprint  TEXT NOT NULL,
    source_bytes INTEGER NOT NULL CHECK (source_bytes >= 0),
    active       INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    UNIQUE (namespace, atom_id, active)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_knowledge_passage_active_model
    ON knowledge_passage_generations(namespace, model, atom_id)
    WHERE active = 1;

CREATE TABLE IF NOT EXISTS knowledge_passages (
    generation TEXT NOT NULL REFERENCES knowledge_passage_generations(generation) ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL CHECK (ordinal >= 0),
    start_byte INTEGER NOT NULL CHECK (start_byte >= 0),
    end_byte   INTEGER NOT NULL CHECK (end_byte > start_byte),
    embedding  BLOB NOT NULL CHECK (length(embedding) > 0),
    PRIMARY KEY (generation, ordinal)
) STRICT, WITHOUT ROWID;

-- Some connections leave foreign key enforcement off. With either setting,
-- withdrawing a generation removes its vectors in the same transaction.
CREATE TRIGGER IF NOT EXISTS knowledge_passage_generations_delete
AFTER DELETE ON knowledge_passage_generations
BEGIN
    DELETE FROM knowledge_passages WHERE generation = OLD.generation;
END;

CREATE TRIGGER IF NOT EXISTS knowledge_passages_atom_update
AFTER UPDATE OF id, namespace, name, content, tags, deleted_at ON knowledge_atoms
WHEN OLD.id IS NOT NEW.id OR OLD.namespace IS NOT NEW.namespace
  OR OLD.name IS NOT NEW.name OR OLD.content IS NOT NEW.content
  OR OLD.tags IS NOT NEW.tags OR OLD.deleted_at IS NOT NEW.deleted_at
BEGIN
    DELETE FROM knowledge_passage_generations
    WHERE namespace = OLD.namespace AND atom_id = OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS knowledge_passages_atom_delete
AFTER DELETE ON knowledge_atoms
BEGIN
    DELETE FROM knowledge_passage_generations
    WHERE namespace = OLD.namespace AND atom_id = OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS knowledge_passages_section_insert
AFTER INSERT ON knowledge_sections
BEGIN
    DELETE FROM knowledge_passage_generations
    WHERE namespace = NEW.namespace AND atom_id = NEW.atom_id;
END;

CREATE TRIGGER IF NOT EXISTS knowledge_passages_section_delete
AFTER DELETE ON knowledge_sections
BEGIN
    DELETE FROM knowledge_passage_generations
    WHERE namespace = OLD.namespace AND atom_id = OLD.atom_id;
END;

-- A moved section changes the ordered inputs on both parents. Vector writes
-- and assignments of the same source values leave existing coverage intact.
CREATE TRIGGER IF NOT EXISTS knowledge_passages_section_update
AFTER UPDATE OF id, namespace, atom_id, heading, content, sort_order ON knowledge_sections
WHEN OLD.id IS NOT NEW.id OR OLD.namespace IS NOT NEW.namespace
  OR OLD.atom_id IS NOT NEW.atom_id OR OLD.heading IS NOT NEW.heading
  OR OLD.content IS NOT NEW.content OR OLD.sort_order IS NOT NEW.sort_order
BEGIN
    DELETE FROM knowledge_passage_generations
    WHERE (namespace = OLD.namespace AND atom_id = OLD.atom_id)
       OR (namespace = NEW.namespace AND atom_id = NEW.atom_id);
END;
