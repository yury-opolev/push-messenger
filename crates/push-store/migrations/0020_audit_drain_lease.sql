-- The sink writer's side of the outbox (docs/audit-trail.md).

-- Only new and empty columns and tables, but the ALTER takes a short exclusive lock on the
-- outbox. Give up rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The full 64-bit id of the transaction that queued the row. The drain compares it with the
-- oldest running transaction, which stays exact past the wraparound of 32-bit xmin. Rows
-- queued before this column have none; they committed before it existed.
ALTER TABLE messaging.audit_outbox ADD COLUMN xact_id xid8;
ALTER TABLE messaging.audit_outbox ALTER COLUMN xact_id SET DEFAULT pg_current_xact_id();

-- The lease of the single drainer. Each drainer that takes the advisory lock raises the
-- generation. A drainer deletes outbox rows only while the generation is still its own, so
-- a drainer that lost its lock can no longer acknowledge records.
CREATE TABLE messaging.audit_drain_lease (
    singleton   boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    generation  bigint NOT NULL CHECK (generation > 0),
    acquired_at timestamptz NOT NULL DEFAULT now()
);
