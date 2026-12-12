-- Postgres replaces SQLite json_each(?2) with jsonb_array_elements_text(?2::jsonb) WITH ORDINALITY.
SELECT atom.*
FROM jsonb_array_elements_text(?2::jsonb) WITH ORDINALITY AS selected(value, ord)
JOIN {schema}.knowledge_atoms AS atom ON atom.id = selected.value
WHERE atom.namespace = ?1 AND atom.deleted_at IS NULL
ORDER BY selected.ord
