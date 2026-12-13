-- Arrival order for a wait. sent_at is the sender's WhatsApp time, so a message kept later can
-- carry an earlier time. live is false for a message imported from the phone's history, which is
-- not a new arrival.
ALTER TABLE inbox_messages ADD COLUMN kept_seq BIGINT;

WITH ordered AS (
	SELECT account_id, chat_type, chat_id, message_id,
		row_number() OVER (
			ORDER BY sent_at, account_id, chat_type, chat_id, message_id
		) AS seq
	FROM inbox_messages
)
UPDATE inbox_messages AS m
SET kept_seq = ordered.seq
FROM ordered
WHERE m.account_id = ordered.account_id
	AND m.chat_type = ordered.chat_type
	AND m.chat_id = ordered.chat_id
	AND m.message_id = ordered.message_id;

ALTER TABLE inbox_messages ALTER COLUMN kept_seq SET NOT NULL;
ALTER TABLE inbox_messages ALTER COLUMN kept_seq ADD GENERATED ALWAYS AS IDENTITY;
-- Adding an identity leaves the sequence at 1, even when the column already holds values.
DO $$
DECLARE
	seq text := pg_get_serial_sequence('inbox_messages', 'kept_seq');
	max_seq bigint;
BEGIN
	SELECT max(kept_seq) INTO max_seq FROM inbox_messages;
	IF max_seq IS NULL THEN
		PERFORM setval(seq, 1, false);
	ELSE
		PERFORM setval(seq, max_seq, true);
	END IF;
END $$;

ALTER TABLE inbox_messages ADD COLUMN live BOOLEAN NOT NULL DEFAULT true;

CREATE INDEX inbox_messages_kept_seq
	ON inbox_messages (account_id, chat_type, chat_id, kept_seq);
-- A wait skips history, so this serves the "kept after" scan without reading those rows
CREATE INDEX inbox_messages_live_kept_seq
	ON inbox_messages (account_id, chat_type, chat_id, kept_seq)
	WHERE live;
