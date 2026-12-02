SELECT kind, COUNT(*) AS count
FROM notes
WHERE deleted_at IS NULL
  AND kind <> 'message'
  AND namespace IN (SELECT value FROM json_each(?1))
GROUP BY kind COLLATE BINARY
