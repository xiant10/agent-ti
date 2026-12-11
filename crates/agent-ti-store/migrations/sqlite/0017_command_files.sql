-- A prompt's files, as JSON: each names an upload already in the conversation's workspace, with
-- its text when the client gave it. The user message written from the command carries them.
ALTER TABLE commands ADD COLUMN files TEXT;
