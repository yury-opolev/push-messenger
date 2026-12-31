-- The events about computers that the audit trail has recorded (docs/audit-trail.md). An event can
-- arrive twice, and its record must not. Rows older than 30 days are deleted.
CREATE TABLE messaging.audit_computer_change (
    event_id uuid PRIMARY KEY,
    noted_at timestamptz NOT NULL DEFAULT now()
);
