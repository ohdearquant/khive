SELECT 1 AS present FROM retrieval_snapshots WHERE index_type = ?1 OR namespace LIKE ?2 LIMIT 1
