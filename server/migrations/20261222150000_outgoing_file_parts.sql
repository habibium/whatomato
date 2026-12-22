-- A file's sealed bytes, 1 MiB of the file a row. Rows held before this keep theirs in
-- outgoing_files.data.
CREATE TABLE outgoing_file_parts (
	file_id UUID NOT NULL REFERENCES outgoing_files (id) ON DELETE CASCADE,
	part INTEGER NOT NULL CHECK (part >= 0),
	data BYTEA NOT NULL,
	PRIMARY KEY (file_id, part)
);

ALTER TABLE outgoing_files
	ALTER COLUMN size TYPE BIGINT,
	ADD COLUMN connection_id UUID REFERENCES agent_connections (id) ON DELETE SET NULL,
	ADD COLUMN link_hash BYTEA UNIQUE,
	ADD COLUMN expires_at TIMESTAMPTZ,
	-- How much has arrived, and in which round: each request to send more starts a new one
	ADD COLUMN received BIGINT NOT NULL DEFAULT 0,
	ADD COLUMN round INTEGER NOT NULL DEFAULT 0,
	-- When a send took the file, which can happen once
	ADD COLUMN attached_at TIMESTAMPTZ;

UPDATE outgoing_files SET attached_at = created_at, received = size;

CREATE INDEX outgoing_files_unattached ON outgoing_files (created_at) WHERE attached_at IS NULL;
CREATE INDEX outgoing_files_uploading ON outgoing_files (connection_id) WHERE attached_at IS NULL;
