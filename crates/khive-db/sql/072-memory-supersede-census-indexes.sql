-- ADR-021 Delta 4 rule 4: bounded core memory/edge census seeks.
-- Core-table ownership follows the schedule/Comm core index migrations.
CREATE INDEX IF NOT EXISTS idx_memory_census_live
ON notes(namespace, id)
WHERE kind = 'memory' AND deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_memory_census_edges
ON graph_edges(namespace, id)
WHERE relation = 'supersedes' AND deleted_at IS NULL;

-- Deliberately includes soft-deleted targets in every namespace.
CREATE INDEX IF NOT EXISTS idx_memory_census_targets
ON notes(id)
WHERE kind = 'memory';
