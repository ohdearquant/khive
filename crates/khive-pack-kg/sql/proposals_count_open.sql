SELECT COUNT(*) AS open_count
FROM proposals_open
WHERE namespace = ?1
AND archived_at IS NULL
AND status = 'open'
