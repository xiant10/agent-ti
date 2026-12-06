-- The twin of migrations/sqlite/0015: a prompt's images, beside its session.
CREATE TABLE session_images (
 tenant_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
 image_id TEXT NOT NULL, command_id TEXT NOT NULL, position BIGINT NOT NULL,
 mime_type TEXT NOT NULL, data TEXT NOT NULL, created_at BIGINT NOT NULL,
 PRIMARY KEY(tenant_id,agent_id,session_id,image_id),
 FOREIGN KEY(tenant_id,agent_id,session_id) REFERENCES sessions(tenant_id,agent_id,session_id)
);
CREATE INDEX session_images_command ON session_images(tenant_id,agent_id,session_id,command_id,position);
