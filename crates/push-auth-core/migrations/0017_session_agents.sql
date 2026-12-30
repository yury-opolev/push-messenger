-- The agents of a computer's sessions (docs/computers.md). The identity of such an agent, in
-- auth.external_identity, is the computer and a hash of the session's reference.

CREATE TABLE auth.session_agent (
    user_id     uuid PRIMARY KEY REFERENCES auth.user_account ON DELETE CASCADE,
    computer_id uuid NOT NULL REFERENCES auth.computer,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Set while the agent is left out of the normal lists.
    archived_at timestamptz
);
CREATE INDEX session_agent_computer ON auth.session_agent (computer_id);
