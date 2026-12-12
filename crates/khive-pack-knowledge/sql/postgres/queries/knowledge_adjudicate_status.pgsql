-- Postgres schema-qualified section adjudication status transition.
UPDATE {schema}.knowledge_sections SET status = '/* new_status */'
WHERE atom_id = ?1 AND section_type = ?2 AND content_hash = ?3 AND status = 'disputed'
