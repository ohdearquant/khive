CREATE INDEX IF NOT EXISTS idx_tool_grants_registry_decided ON tool_grants(registry_id, decided_at)
WHERE registry_id IS NOT NULL;
