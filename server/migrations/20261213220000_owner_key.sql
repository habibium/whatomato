-- One X25519 key per user, wrapped under a key Argon2id derives from their password. Capture
-- seals to the public key. A connection is given a copy only in a request that presents the
-- password. A reset deletes these seals; connections that already had a copy keep it.
CREATE TABLE owner_inbox_keys (
	user_id UUID PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
	public_key BYTEA NOT NULL,
	salt BYTEA NOT NULL,
	memory_kib INTEGER NOT NULL,
	iterations INTEGER NOT NULL,
	parallelism INTEGER NOT NULL,
	wrap BYTEA NOT NULL
);

CREATE TABLE owner_seals (
	account_id UUID NOT NULL,
	chat_type TEXT NOT NULL,
	chat_id TEXT NOT NULL,
	message_id TEXT NOT NULL,
	user_id UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	kind TEXT NOT NULL CHECK (kind IN ('body', 'edit', 'reaction')),
	seq INTEGER NOT NULL CHECK (seq >= 0),
	sealed BYTEA NOT NULL,
	PRIMARY KEY (account_id, chat_type, chat_id, message_id, user_id, kind, seq),
	FOREIGN KEY (account_id, chat_type, chat_id, message_id)
		REFERENCES inbox_messages (account_id, chat_type, chat_id, message_id) ON DELETE CASCADE
);

CREATE INDEX owner_seals_user ON owner_seals (user_id, kind);

-- The connection key, and when the owner typed their password the owner key, each wrapped under
-- the authorization code. The exchange opens them. Null on a row from before this, which makes a
-- new connection key and copies nothing.
ALTER TABLE agent_sign_ins
	ADD COLUMN inbox_public BYTEA,
	ADD COLUMN inbox_wrap BYTEA,
	ADD COLUMN owner_wrap BYTEA;

-- `held_code` is the device code sealed with ENCRYPTION_KEY, only until the owner answers, so
-- approval can wrap the connection key under it. The other two columns match agent_sign_ins.
ALTER TABLE oauth_device_codes
	ADD COLUMN held_code BYTEA,
	ADD COLUMN inbox_public BYTEA,
	ADD COLUMN inbox_wrap BYTEA,
	ADD COLUMN owner_wrap BYTEA;
