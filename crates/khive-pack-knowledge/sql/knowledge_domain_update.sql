UPDATE {schema}.knowledge_domains SET name=?1, description=?2, tags=?3, members=?4, updated_at=?5
WHERE id=?6 AND namespace=?7
