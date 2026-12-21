-- Whether the last run of message-svc had audit on (docs/audit-trail.md). A run with
-- audit off reads it once at startup. When the last run had audit on, that run marks every
-- recorded conversation as no longer recorded, once, and then writes that audit is off.
-- A deployment that never turned audit on has no row.
CREATE TABLE messaging.audit_run (
    singleton  boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    enabled    boolean NOT NULL,
    changed_at timestamptz NOT NULL
);

-- The recorded conversations, which that run reads in batches.
CREATE INDEX audit_conversation_recorded
    ON messaging.audit_conversation_state (conversation_id) WHERE recorded;
