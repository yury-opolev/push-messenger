-- People may now be disabled. The agent branch is unchanged from 0006.
ALTER TABLE auth.user_account DROP CONSTRAINT user_account_kind_check;
ALTER TABLE auth.user_account ADD CONSTRAINT user_account_kind_check CHECK (
    (kind = 'user' AND owner_user_id IS NULL)
    OR (kind = 'agent' AND owner_user_id IS NOT NULL AND owner_user_id <> user_id
        AND email IS NULL AND password_hash IS NULL));

ALTER TABLE auth.user_account
    ADD COLUMN is_admin boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT user_account_admin_is_human CHECK (NOT is_admin OR kind = 'user');

CREATE TABLE auth.invitation (
    invitation_id uuid PRIMARY KEY,
    -- Erased when used or revoked, as auth.agent_enrollment does.
    code_hash bytea UNIQUE CHECK (octet_length(code_hash) = 32),
    note text CHECK (char_length(note) BETWEEN 1 AND 80),
    -- NULL: made by the operator through the operator admin API.
    created_by uuid REFERENCES auth.user_account ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    used_by uuid REFERENCES auth.user_account ON DELETE SET NULL,
    revoked_at timestamptz,
    CHECK (expires_at > created_at),
    CHECK (used_at IS NULL OR revoked_at IS NULL),
    CHECK ((code_hash IS NULL) = (used_at IS NOT NULL OR revoked_at IS NOT NULL))
);
CREATE INDEX invitation_created ON auth.invitation (created_at DESC);
