-- Postgres schema-qualified section embedding count query.
SELECT count(*) AS cnt FROM {schema}.knowledge_sections s
JOIN {schema}.knowledge_atoms a
  ON a.id = s.atom_id AND a.namespace = s.namespace AND a.deleted_at IS NULL
WHERE s.namespace = ?1/* atom_filter *//* null_filter */
