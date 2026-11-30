-- A delivery that reacts to a message: `body` holds the emoji, empty to take a reaction back
ALTER TABLE deliveries ADD COLUMN react_to TEXT;

ALTER TABLE agent_approvals
	DROP CONSTRAINT agent_approvals_kind_check,
	ADD CONSTRAINT agent_approvals_kind_check
		CHECK (kind IN ('send', 'schedule_create', 'schedule_update', 'react'));
