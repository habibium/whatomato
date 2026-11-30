-- `label_flags` is absent until a `regular` snapshot records a projection. Its low bit is
-- completeness; the next bit is set when `whatsapp_chat_label_entries` holds that projection.
-- `chat_jid` is empty on a label's own row and the chat on a membership row.
ALTER TABLE whatsapp_app_state_versions
	ADD COLUMN label_version BIGINT,
	ADD COLUMN label_flags INTEGER;

CREATE TABLE whatsapp_chat_label_entries (
	account_id UUID NOT NULL REFERENCES whatsapp_accounts (id) ON DELETE CASCADE,
	label_id TEXT NOT NULL,
	chat_jid TEXT NOT NULL,
	sealed BYTEA NOT NULL,
	PRIMARY KEY (account_id, label_id, chat_jid)
);
