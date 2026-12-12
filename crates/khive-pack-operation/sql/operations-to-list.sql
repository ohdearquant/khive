SELECT o.operation_id, o.namespace, o.definition_namespace, o.definition_id,
    o.definition_version, o.definition_digest, o.parent_operation_id, o.opened_at_us,
    o.opened_unapproved, o.opened_as_of_us
FROM operations AS o
WHERE o.namespace = ?1
    AND (?2 IS NULL OR o.opened_at_us >= ?2)
    AND (?3 IS NULL OR o.opened_at_us < ?3)
    AND (?4 IS NULL OR (o.definition_id IS NOT NULL OR EXISTS (SELECT 1 FROM operation_records AS t
        WHERE t.operation_id = o.operation_id AND t.kind = 'typing')) = ?4)
    AND (?5 IS NULL OR EXISTS (SELECT 1 FROM operation_records AS g
        WHERE g.operation_id = o.operation_id AND g.kind = 'goal'
            AND json_extract(CAST(g.payload_bytes AS TEXT), '$.goal') = ?5))
    AND (?6 IS NULL OR EXISTS (SELECT 1 FROM operation_records AS b
        WHERE b.operation_id = o.operation_id AND b.kind = 'binding'
            AND json_extract(CAST(b.payload_bytes AS TEXT), '$.identity.kind') = ?6
            AND json_extract(CAST(b.payload_bytes AS TEXT), '$.identity.key') = ?7
            AND NOT EXISTS (SELECT 1 FROM operation_records AS s
                WHERE s.operation_id = b.operation_id AND s.supersedes_sequence = b.sequence)))
    AND (?8 IS NULL OR o.opened_at_us > ?8 OR (o.opened_at_us = ?8 AND o.operation_id > ?9))
    -- A typing record types its operation whether or not a later record names it in
    -- supersedes_sequence, as the header and the typing reads take it: operation.record never
    -- supersedes one, and only a records document can load a record that does.
    AND (?10 IS NULL OR o.definition_id = ?10 OR (o.definition_id IS NULL AND EXISTS (
        SELECT 1 FROM operation_records AS y
        WHERE y.operation_id = o.operation_id AND y.kind = 'typing'
            AND json_extract(CAST(y.payload_bytes AS TEXT), '$.type') = ?10)))
    AND (?11 IS NULL OR o.parent_operation_id = ?11)
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?12
