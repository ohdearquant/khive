-- ADR-014 Amendment 7: bounded recovery in first-pending order.
-- No derived columns: V63 insert/replace writers remain compatible.
CREATE INDEX IF NOT EXISTS idx_pending_entity_indexes_order
ON pending_entity_indexes(first_pending_at, entity_id);
