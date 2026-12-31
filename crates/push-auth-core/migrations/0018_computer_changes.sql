-- Give up rather than hold up every sign-in behind a long transaction; the migration runs again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE auth.computer
    -- How it was connected last. Null for a computer from before this migration.
    ADD COLUMN connected_by text CHECK (connected_by IN ('browser', 'code')),
    -- True from the connection until its owner has seen it (docs/computers.md).
    ADD COLUMN is_new boolean NOT NULL DEFAULT false;

-- `computer.changed` is for the audit trail, and tells the owner of a new computer. The rows that
-- are here fit the shorter list before, so they need no check that would hold the lock.
ALTER TABLE auth.outbox DROP CONSTRAINT outbox_kind_check;
ALTER TABLE auth.outbox ADD CONSTRAINT outbox_kind_check CHECK (kind IN (
    'email.send', 'user.verified', 'user.password_reset',
    'device.registered', 'device.revoked', 'agent.enrolled', 'user.deleted',
    'computers.changed', 'session.archived', 'computer.changed')) NOT VALID;
