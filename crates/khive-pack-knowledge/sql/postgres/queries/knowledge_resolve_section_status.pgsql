-- Postgres schema-qualified lookup for section lifecycle resolution.
SELECT content_hash FROM {schema}.knowledge_sections
WHERE atom_id = ?1 AND section_type = ?2 AND /* status_filter *//* hash_filter */
