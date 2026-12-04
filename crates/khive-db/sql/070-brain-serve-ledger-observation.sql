ALTER TABLE brain_serve_ledger ADD COLUMN rank INTEGER;
ALTER TABLE brain_serve_ledger ADD COLUMN served_to_actor TEXT;

CREATE INDEX IF NOT EXISTS idx_brain_serve_ledger_recall_window
    ON brain_serve_ledger(namespace, served_at)
    WHERE consumer_kind = 'recall';
