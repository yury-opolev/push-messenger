-- Computers that a person connected once (docs/computers.md).

-- When the person last signed in; a refresh does not count. People who were here before this
-- migration start with its time, so no rule about it ends anything at once.
ALTER TABLE auth.user_account ADD COLUMN signed_in_at timestamptz NOT NULL DEFAULT now();

CREATE TABLE auth.computer (
    computer_id    uuid PRIMARY KEY,
    owner_user_id  uuid NOT NULL REFERENCES auth.user_account,
    name           text NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    key_thumbprint text NOT NULL CHECK (length(key_thumbprint) = 43),
    created_at     timestamptz NOT NULL DEFAULT now(),
    last_used_at   timestamptz NOT NULL DEFAULT now(),
    ended_at       timestamptz,
    ended_reason   text CHECK (ended_reason IN ('disconnected', 'expired')),
    CHECK ((ended_at IS NULL) = (ended_reason IS NULL)),
    -- The same person finds the same computer again, and its sessions.
    CONSTRAINT computer_owner_key UNIQUE (owner_user_id, key_thumbprint)
);
-- A key is one connected computer, whoever owns it.
CREATE UNIQUE INDEX computer_connected_key ON auth.computer (key_thumbprint)
    WHERE ended_at IS NULL;

-- A code that connects one computer, deleted when used. A code that the browser hands over is
-- bound to a key and a verifier; a code that a person types is bound to neither.
CREATE TABLE auth.computer_grant (
    code_hash         bytea PRIMARY KEY CHECK (octet_length(code_hash) = 32),
    owner_user_id     uuid NOT NULL REFERENCES auth.user_account ON DELETE CASCADE,
    consent_device_id uuid NOT NULL REFERENCES auth.device,
    name              text CHECK (length(name) BETWEEN 1 AND 64),
    key_thumbprint    text CHECK (length(key_thumbprint) = 43),
    challenge         text CHECK (length(challenge) = 43),
    expires_at        timestamptz NOT NULL,
    CHECK (num_nulls(name, key_thumbprint, challenge) IN (0, 3))
);
CREATE INDEX computer_grant_expiry ON auth.computer_grant (expires_at);
