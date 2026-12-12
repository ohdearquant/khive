-- Postgres uses ON CONFLICT DO NOTHING in place of SQLite INSERT OR IGNORE.
INSERT INTO {schema}.comm_topic
    (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 1)
ON CONFLICT DO NOTHING
