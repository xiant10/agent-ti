-- Skill workflows were removed, and with them the trace of the flow a session last ran.
ALTER TABLE sessions DROP COLUMN flow;
