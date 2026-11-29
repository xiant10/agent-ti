-- Replicas sharing one store (Postgres) take each other's runs over when one stops. A command
-- records the replica that admitted it and the one running it; each replica keeps its heartbeat
-- here. A run whose runner's heartbeat is older than the lease goes back to the queue, and the
-- next claim's attempt fences the stale runner's writes. On SQLite, one process, they're
-- recorded and otherwise unused.
ALTER TABLE commands ADD COLUMN runner TEXT;
ALTER TABLE commands ADD COLUMN admitted_by TEXT;
ALTER TABLE commands ADD COLUMN admitted_at INTEGER;
-- incarnation: one process's run of the replica, so two processes can't use one name at once.
CREATE TABLE replicas (instance TEXT PRIMARY KEY, incarnation TEXT NOT NULL, heartbeat_at INTEGER NOT NULL);
