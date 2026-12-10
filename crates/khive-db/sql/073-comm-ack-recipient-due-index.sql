-- A recipient reads only its own due acknowledgements, so entries of other
-- recipients in the same store cannot fill its page.
CREATE INDEX IF NOT EXISTS idx_comm_ack_recipient_due
    ON comm_ack_work(state, json_extract(binding, '$.recipient_agent_id'),
                     created_at, delivery_attempt_id, not_before);
