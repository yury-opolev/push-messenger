-- The agents of a computer's sessions (docs/computers.md). The identity of such an agent, in
-- auth.external_identity, is the computer and a hash of the session's reference.

CREATE TABLE auth.session_agent (
    user_id     uuid PRIMARY KEY REFERENCES auth.user_account ON DELETE CASCADE,
    computer_id uuid NOT NULL REFERENCES auth.computer,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- The last time the owner wrote to an archived one; the days offline count from here too.
    woken_at    timestamptz,
    -- Set while the agent is left out of the normal lists.
    archived_at timestamptz
);
CREATE INDEX session_agent_computer ON auth.session_agent (computer_id);

-- `computers.changed` tells the owner's devices that a computer or a session changed.
-- `session.archived` takes the chat out of the owner's list, or puts it back.
ALTER TABLE auth.outbox DROP CONSTRAINT outbox_kind_check;
ALTER TABLE auth.outbox ADD CONSTRAINT outbox_kind_check CHECK (kind IN (
    'email.send', 'user.verified', 'user.password_reset',
    'device.registered', 'device.revoked', 'agent.enrolled', 'user.deleted',
    'computers.changed', 'session.archived'));
