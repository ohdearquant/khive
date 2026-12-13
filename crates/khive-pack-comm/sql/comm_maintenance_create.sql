CREATE TABLE IF NOT EXISTS comm_maintenance (
    step TEXT NOT NULL PRIMARY KEY CHECK (step = 'quarantine_readdress'),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    completed_at INTEGER NOT NULL
)
