SELECT kind, COUNT(*) AS count
FROM notes
WHERE deleted_at IS NULL
  AND kind <> 'message'
  AND namespace IN (SELECT value FROM json_each(?1))
  AND id IN (
      SELECT source_id
      FROM graph_edges
      WHERE target_id = ?2
        AND relation = 'annotates'
        AND deleted_at IS NULL
  )
GROUP BY kind COLLATE BINARY
