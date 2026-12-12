SELECT kind, COUNT(*) FROM entities WHERE deleted_at IS NULL GROUP BY kind
