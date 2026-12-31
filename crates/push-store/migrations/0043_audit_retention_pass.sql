-- How the last retention pass of push-audit ended (docs/audit-trail.md, "The hourly pass"). It has
-- one row, and none before the first pass.
CREATE TABLE messaging.audit_retention_pass (
    is_only          boolean PRIMARY KEY DEFAULT true CHECK (is_only),
    -- When the last pass that did all its steps began.
    last_complete_at timestamptz,
    -- True when a step of the last pass failed.
    last_failed      boolean NOT NULL
);
