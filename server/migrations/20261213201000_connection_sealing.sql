-- Kept messages are sealed to each reading connection. Rows sealed with ENCRYPTION_KEY cannot be
-- re-wrapped, so the window starts empty and fills from messages that arrive after this.
DELETE FROM inbox_messages;
DELETE FROM history_chunks;

ALTER TABLE inbox_messages DROP COLUMN body;
ALTER TABLE inbox_messages DROP COLUMN terms;

-- The connection's X25519 public key, and the private key wrapped by its access key. A connection
-- that signs in leaves `wrap` null: each of its tokens holds its own wrap, replaced on refresh.
CREATE TABLE connection_inbox_keys (
	connection_id UUID PRIMARY KEY REFERENCES agent_connections (id) ON DELETE CASCADE,
	public_key BYTEA NOT NULL,
	wrap BYTEA
);

ALTER TABLE agent_tokens
	ADD COLUMN access_wrap BYTEA,
	ADD COLUMN refresh_wrap BYTEA;

-- One ciphertext per connection that could read the message when it was kept. `body` is the
-- original; `edit` replaces its text; `reaction` is appended and folded by the reader.
CREATE TABLE inbox_seals (
	account_id UUID NOT NULL,
	chat_type TEXT NOT NULL,
	chat_id TEXT NOT NULL,
	message_id TEXT NOT NULL,
	connection_id UUID NOT NULL REFERENCES agent_connections (id) ON DELETE CASCADE,
	kind TEXT NOT NULL CHECK (kind IN ('body', 'edit', 'reaction')),
	seq INTEGER NOT NULL CHECK (seq >= 0),
	sealed BYTEA NOT NULL,
	PRIMARY KEY (account_id, chat_type, chat_id, message_id, connection_id, kind, seq),
	FOREIGN KEY (account_id, chat_type, chat_id, message_id)
		REFERENCES inbox_messages (account_id, chat_type, chat_id, message_id) ON DELETE CASCADE
);

CREATE INDEX inbox_seals_connection ON inbox_seals (connection_id, kind);

-- Sender and quoted text for a reply or reaction the queue sends later, without the connection's
-- credential. Sealed with ENCRYPTION_KEY. Null when the delivery does neither.
ALTER TABLE deliveries ADD COLUMN held_quote BYTEA;
