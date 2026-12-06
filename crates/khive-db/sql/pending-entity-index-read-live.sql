SELECT namespace, version,
       (deleted_at IS NOT NULL OR merged_into IS NOT NULL) AS inactive
FROM entities WHERE id = ?1;
