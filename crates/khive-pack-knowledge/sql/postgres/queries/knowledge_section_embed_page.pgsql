-- Postgres schema-qualified section embedding keyset page query.
SELECT s.id AS id, s.heading AS heading, s.content AS content, a.name AS atom_name
FROM {schema}.knowledge_sections s
JOIN {schema}.knowledge_atoms a
  ON a.id = s.atom_id AND a.namespace = s.namespace AND a.deleted_at IS NULL
WHERE s.namespace = ?1/* atom_clause *//* null_filter *//* keyset_clause */
ORDER BY s.id LIMIT ?/* limit_pos */
