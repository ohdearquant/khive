-- Postgres replaces SQLite json_each(d.members) with LATERAL jsonb_array_elements_text and qualifies the store schema.
SELECT DISTINCT d.id AS domain_id, a.id AS atom_id, a.name, a.content
FROM {schema}.knowledge_domains AS d
LEFT JOIN LATERAL jsonb_array_elements_text(COALESCE(NULLIF(d.members, ''), '[]')::jsonb) AS member(value) ON TRUE
LEFT JOIN {schema}.knowledge_atoms AS a
  ON a.namespace = d.namespace
 AND a.slug = member.value
 AND a.deleted_at IS NULL
WHERE d.namespace = ?1
  AND d.id IN (/* placeholders */)
  AND d.deleted_at IS NULL
