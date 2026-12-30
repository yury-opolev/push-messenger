-- The agents of a computer's sessions: whom they may reach is narrower than for other agents.
-- The foreign key takes a lock on messaging.agent_owner. Give up rather than hold up the
-- service; the migration runs again.
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.session_agent (
    agent_user_id uuid PRIMARY KEY REFERENCES messaging.agent_owner (agent_user_id),
    computer_id   uuid NOT NULL,
    -- When auth-svc last archived it or brought it back. The events may come in any order.
    archive_changed_at timestamptz
);
