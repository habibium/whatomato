-- A device authorization (RFC 8628): the CLI asks here, the owner types the user code on
-- `/device`, and the CLI polls until it may exchange the device code for tokens. Only hashes are
-- kept. The device code is the secret; the user code is short, so guesses are rate-limited as well.
-- A row stays a day past its expiry so a late poll still hears that it ended.
CREATE TABLE oauth_device_codes (
	id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	device_code_hash BYTEA NOT NULL UNIQUE,
	user_code_hash BYTEA NOT NULL UNIQUE,
	client_id TEXT NOT NULL,
	client_name TEXT NOT NULL,
	user_id UUID REFERENCES users (id) ON DELETE CASCADE,
	connection_id UUID REFERENCES agent_connections (id) ON DELETE CASCADE,
	name TEXT,
	"grant" JSONB,
	-- pending until the owner answers; approved carries the connection to make; denied and used
	-- are finished. Tokens are issued once, at the poll that finds it approved.
	status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied', 'used')),
	interval_seconds INT NOT NULL DEFAULT 5 CHECK (interval_seconds BETWEEN 1 AND 60),
	last_polled_at TIMESTAMPTZ,
	expires_at TIMESTAMPTZ NOT NULL,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	CHECK ((name IS NULL) = ("grant" IS NULL)),
	CHECK (status <> 'approved' OR user_id IS NOT NULL),
	CHECK (
		status <> 'approved'
		OR (connection_id IS NULL) <> (name IS NULL)
	)
);

CREATE INDEX oauth_device_codes_expires_at ON oauth_device_codes (expires_at);
