INSERT OR IGNORE INTO comm_topic
    (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 1)
