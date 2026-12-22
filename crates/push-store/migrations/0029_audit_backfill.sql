-- The one-time backfill of the audit trail (docs/audit-trail.md, "Backfill"). One row says
-- that the backfill began, how far it got (the last message read, in the order of
-- (conversation, seq)) and what it recorded. The row is never deleted, so the backfill runs
-- once ever, however often the setting is switched. No foreign key: the cursor may name a
-- conversation that is gone. Only message-svc reads and writes it; no other role has a grant.
CREATE TABLE messaging.audit_backfill (
    singleton           boolean     PRIMARY KEY DEFAULT true CHECK (singleton),
    started_at          timestamptz NOT NULL,
    config_version      text        NOT NULL,
    cursor_conversation uuid        NOT NULL,
    cursor_seq          bigint      NOT NULL CHECK (cursor_seq >= 0),
    conversations       bigint      NOT NULL DEFAULT 0 CHECK (conversations >= 0),
    messages            bigint      NOT NULL DEFAULT 0 CHECK (messages >= 0),
    finished_at         timestamptz
);
