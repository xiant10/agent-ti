-- The twin of migrations/sqlite/0014: who admitted and who runs each command, and each replica's
-- heartbeat, in the database's own clock (now_ms), so replicas' clocks don't matter.
ALTER TABLE commands ADD COLUMN runner TEXT;
ALTER TABLE commands ADD COLUMN admitted_by TEXT;
ALTER TABLE commands ADD COLUMN admitted_at BIGINT;
CREATE TABLE replicas (instance TEXT PRIMARY KEY, incarnation TEXT NOT NULL, heartbeat_at BIGINT NOT NULL);
CREATE FUNCTION now_ms() RETURNS bigint LANGUAGE sql VOLATILE AS $$
  SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint
$$;
