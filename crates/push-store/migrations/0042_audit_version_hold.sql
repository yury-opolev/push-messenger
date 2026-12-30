-- The versions of archive objects that are under a legal hold, as push-audit last saw them
-- (docs/audit-trail.md, "Legal hold"). Azure's hold names no owner, so this table does. It takes
-- the place of messaging.audit_hold_state, which only older versions of push-audit use.
CREATE TABLE messaging.audit_version_hold (
    name       text    NOT NULL,
    version    text    NOT NULL,
    -- The day of the archive object.
    day        date    NOT NULL,
    -- True when push-audit set the hold, and only then does push-audit clear it.
    own        boolean NOT NULL,
    -- True from right before a clear until its outcome is known.
    clearing   boolean NOT NULL DEFAULT false,
    -- When the archive last refused to clear it.
    refused_at timestamptz,
    PRIMARY KEY (name, version)
);
