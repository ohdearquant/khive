-- ?1/?2: inclusive/exclusive UUID prefix range, ?3: exclusive target boundary or ''.
-- ?4: remaining row budget, 0..=1000. Return all memory targets, including tombstones.
-- IDs/namespaces are INTERNAL evidence, never expose them as an outward cursor.
-- Separate guarded arms give SQLite exactly one lower seek bound in either case.
SELECT id, namespace, deleted_at
FROM notes INDEXED BY idx_memory_census_targets
WHERE ?3 = '' AND kind = 'memory' AND id >= ?1 AND id < ?2
UNION ALL
SELECT id, namespace, deleted_at
FROM notes INDEXED BY idx_memory_census_targets
WHERE ?3 <> '' AND ?3 >= ?1 AND kind = 'memory' AND id > ?3 AND id < ?2
ORDER BY id
LIMIT CASE WHEN typeof(?4) = 'integer' AND ?4 BETWEEN 0 AND 1000 THEN ?4 ELSE 0 END;
