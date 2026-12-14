CREATE TABLE IF NOT EXISTS comm_maintenance (
    step TEXT NOT NULL CHECK (step = 'quarantine_readdress'),
    namespace TEXT NOT NULL CHECK (length(trim(namespace)) > 0),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    completed_at INTEGER NOT NULL,
    PRIMARY KEY (step, namespace)
)
