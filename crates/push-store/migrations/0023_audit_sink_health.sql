-- The bound of the audit outbox, the sink writer's heartbeat and its outages
-- (docs/audit-trail.md, "Heartbeat and outages").

-- New tables and columns only, but the ALTERs take short exclusive locks. Give up rather
-- than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The records waiting in the outbox that count against buffer.maxRecords, in 16 shards.
-- A transaction counts its records in the shard of its transaction id. Each shard holds a
-- slice of the bound, so the sum never passes it. The drain lowers the count in the
-- transaction that deletes the rows.
CREATE TABLE messaging.audit_capacity (
    shard   smallint PRIMARY KEY CHECK (shard >= 0 AND shard < 16),
    pending bigint NOT NULL DEFAULT 0 CHECK (pending >= 0)
);
INSERT INTO messaging.audit_capacity (shard) SELECT generate_series(0, 15);

-- The shard a row counts in. NULL for the trail's own records, which do not count, and for
-- rows queued before this migration.
ALTER TABLE messaging.audit_outbox ADD COLUMN capacity_shard smallint;

-- Records refused over the bound, by shard, with the first refusal. A refusal is counted in
-- the chat transaction, so a change that rolls back counts nothing.
CREATE TABLE messaging.audit_refusal (
    shard    smallint PRIMARY KEY CHECK (shard >= 0 AND shard < 16),
    refused  bigint NOT NULL DEFAULT 0 CHECK (refused >= 0),
    first_at timestamptz
);
INSERT INTO messaging.audit_refusal (shard) SELECT generate_series(0, 15);

-- The open outage that push-audit noticed: since when, the rows waiting before it drained
-- any, and the highest outbox id then. refused and refused_since copy the refusals not yet
-- reported, for alerts. config_version: the settings of the last audit.config record.
ALTER TABLE messaging.audit_sink_state
    ADD COLUMN config_version text,
    ADD COLUMN refused_since timestamptz,
    ADD COLUMN outage_since timestamptz,
    ADD COLUMN outage_buffered bigint CHECK (outage_buffered >= 0),
    ADD COLUMN outage_watermark bigint;
INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING;
