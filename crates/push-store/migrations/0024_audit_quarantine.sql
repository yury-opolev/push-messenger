-- Outbox rows that hold no valid record, moved aside by push-audit (docs/audit-trail.md,
-- "Unreadable outbox rows").

-- A new table and new columns only, but the ALTER takes a short exclusive lock. Give up
-- rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- push-audit moves such a row here under the drain lease, in the transaction that deletes it
-- from the outbox and queues an outbox.quarantined record. The delete frees the row's place
-- in the bound once. The raw payload stays here for an operator; the trail keeps only the id
-- and a reason.
CREATE TABLE messaging.audit_quarantine (
    id              bigint PRIMARY KEY,
    occurred_at     timestamptz NOT NULL,
    kind            text NOT NULL,
    conversation_id uuid,
    payload         text NOT NULL,
    config_version  text NOT NULL,
    capacity_shard  smallint,
    -- A label for the trail, such as invalid_json, and the reader's full error.
    reason          text NOT NULL,
    detail          text NOT NULL,
    generation      bigint NOT NULL CHECK (generation > 0),
    quarantined_at  timestamptz NOT NULL DEFAULT now()
);

-- For alerts: how many rows were moved aside, and when the last one was.
ALTER TABLE messaging.audit_sink_state
    ADD COLUMN quarantined bigint NOT NULL DEFAULT 0 CHECK (quarantined >= 0),
    ADD COLUMN quarantined_at timestamptz;
