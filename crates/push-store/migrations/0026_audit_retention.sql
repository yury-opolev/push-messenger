-- Retention, legal hold and erasure of the audit trail (docs/audit-trail.md, "Retention").
-- New tables only, so nothing takes a lock on a table that message-svc uses.

-- The accounts that were deleted, from the trail's marks and the tombstones. The earliest
-- time wins. The sink writer keeps it up to date.
CREATE TABLE messaging.audit_deleted_subject (
    subject    uuid        PRIMARY KEY,
    deleted_at timestamptz NOT NULL,
    -- `mark` or `tombstone`.
    source     text        NOT NULL
);

-- The days whose archive objects may now be deleted by the lifecycle rule of the archive.
-- An object of such a day that is missing is not tampering.
CREATE TABLE messaging.audit_expired_day (
    shard      integer     NOT NULL,
    day        date        NOT NULL,
    expired_at timestamptz NOT NULL,
    PRIMARY KEY (shard, day)
);

-- Whether the archive holds a legal hold on its objects, and how far the sweep that sets or
-- clears it has come. One row.
CREATE TABLE messaging.audit_hold_state (
    singleton    boolean     PRIMARY KEY DEFAULT true CHECK (singleton),
    held         boolean     NOT NULL,
    swept_through date,
    updated_at   timestamptz NOT NULL
);
