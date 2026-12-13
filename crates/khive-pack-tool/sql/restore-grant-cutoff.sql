SELECT restored.id,
    (SELECT MAX(grants.decided_at)
        FROM tool_grants AS grants
        WHERE grants.registry_id = restored.id) AS latest_decided_at
FROM entities AS restored
WHERE restored.id = ?1;
