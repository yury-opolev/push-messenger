-- The versions of archive objects that are under a legal hold, as far as push-audit knows
-- (docs/audit-trail.md, "Legal hold"). Azure's hold names no owner, so this table does.
CREATE TABLE messaging.audit_version_hold (
    name       text        NOT NULL,
    version    text        NOT NULL,
    -- The day of the records in the object.
    day        date        NOT NULL,
    -- True when push-audit set the hold, and only then does push-audit clear it.
    own        boolean     NOT NULL,
    -- When the archive last refused to clear it.
    refused_at timestamptz,
    seen_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (name, version)
);
