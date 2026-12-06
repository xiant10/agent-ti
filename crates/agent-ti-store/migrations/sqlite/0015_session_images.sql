-- A prompt's images, beside its session: kept out of `messages.payload` so that transcripts and
-- events stay small. A user message names its images by `image_id`, a random ID, and the bytes are
-- base64 as the prompt gave them. They go with their session (SESSION_TABLES).
CREATE TABLE session_images (
 tenant_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
 image_id TEXT NOT NULL, command_id TEXT NOT NULL, position INTEGER NOT NULL,
 mime_type TEXT NOT NULL, data TEXT NOT NULL, created_at INTEGER NOT NULL,
 PRIMARY KEY(tenant_id,agent_id,session_id,image_id),
 FOREIGN KEY(tenant_id,agent_id,session_id) REFERENCES sessions(tenant_id,agent_id,session_id)
);
CREATE INDEX session_images_command ON session_images(tenant_id,agent_id,session_id,command_id,position);
