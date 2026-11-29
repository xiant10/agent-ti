-- The session archive's outbox (the workspace's contracts/sessions/). Each change to a top-level
-- session's neutral record adds a numbered row here in the same transaction as the change, so
-- nothing accepted goes unarchived; the shipper builds each record from the row it points at and
-- removes rows once t10-sessions has stored them. Child sessions (sub-agents) aren't archived.
--
-- Triggers write only once store_meta has archive = 'on', which the first start with an archive
-- configured sets, after numbering every existing session (the backfill). It stays on, so a
-- store that later runs without an archive keeps its outbox and ships it when one is back.
ALTER TABLE sessions ADD COLUMN continues_from TEXT;

CREATE TABLE archive_seq (session_id TEXT PRIMARY KEY, next INTEGER NOT NULL);
CREATE TABLE archive_outbox (
 session_id TEXT NOT NULL, seq INTEGER NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN ('session.created','message','session.updated','session.closed')),
 message_sequence INTEGER, at INTEGER NOT NULL,
 PRIMARY KEY(session_id, seq)
);
CREATE INDEX archive_outbox_at ON archive_outbox(at);
-- Holds from the lifecycle feed: the store's own retention skips what they cover.
CREATE TABLE archive_holds (
 tenant_id TEXT NOT NULL, scope TEXT NOT NULL CHECK(scope IN ('owner','tenant')), owner_user_id TEXT NOT NULL DEFAULT '',
 PRIMARY KEY(tenant_id, scope, owner_user_id)
);

CREATE TRIGGER archive_created AFTER INSERT ON sessions
 WHEN NEW.parent IS NULL AND EXISTS (SELECT 1 FROM store_meta WHERE key='archive' AND value='on')
BEGIN
 INSERT INTO archive_seq(session_id,next) VALUES (NEW.session_id,1)
  ON CONFLICT(session_id) DO UPDATE SET next=next+1;
 INSERT INTO archive_outbox(session_id,seq,kind,at)
  VALUES (NEW.session_id,(SELECT next FROM archive_seq WHERE session_id=NEW.session_id),'session.created',NEW.created_at);
END;

CREATE TRIGGER archive_message AFTER INSERT ON messages
 WHEN json_extract(NEW.payload,'$.role') IN ('user','assistant')
  AND EXISTS (SELECT 1 FROM archive_seq WHERE session_id=NEW.session_id)
BEGIN
 UPDATE archive_seq SET next=next+1 WHERE session_id=NEW.session_id;
 INSERT INTO archive_outbox(session_id,seq,kind,message_sequence,at)
  VALUES (NEW.session_id,(SELECT next FROM archive_seq WHERE session_id=NEW.session_id),'message',NEW.sequence,
   COALESCE(NEW.created_at,CAST(strftime('%s','now') AS INTEGER)*1000));
END;

-- A title is the metadata's, as session.update sets it, or else the session's name.
CREATE TRIGGER archive_retitled AFTER UPDATE OF name, metadata ON sessions
 WHEN COALESCE(json_extract(NEW.metadata,'$.title'),NEW.name)<>COALESCE(json_extract(OLD.metadata,'$.title'),OLD.name)
  AND EXISTS (SELECT 1 FROM archive_seq WHERE session_id=NEW.session_id)
BEGIN
 UPDATE archive_seq SET next=next+1 WHERE session_id=NEW.session_id;
 INSERT INTO archive_outbox(session_id,seq,kind,at)
  VALUES (NEW.session_id,(SELECT next FROM archive_seq WHERE session_id=NEW.session_id),'session.updated',CAST(strftime('%s','now') AS INTEGER)*1000);
END;

CREATE TRIGGER archive_closed AFTER UPDATE OF status ON sessions
 WHEN NEW.status='closed' AND OLD.status<>'closed' AND EXISTS (SELECT 1 FROM archive_seq WHERE session_id=NEW.session_id)
BEGIN
 UPDATE archive_seq SET next=next+1 WHERE session_id=NEW.session_id;
 INSERT INTO archive_outbox(session_id,seq,kind,at)
  VALUES (NEW.session_id,(SELECT next FROM archive_seq WHERE session_id=NEW.session_id),'session.closed',CAST(strftime('%s','now') AS INTEGER)*1000);
END;
