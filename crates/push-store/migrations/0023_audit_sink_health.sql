-- The bound of the audit outbox, the sink writer's heartbeat and its outages
-- (docs/audit-trail.md, "Heartbeat and outages").

-- New tables and columns only, but the ALTERs take short exclusive locks. Give up rather
-- than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The bound of the outbox, in 16 shards. A transaction counts its records in the shard of
-- its transaction id; each shard holds a slice of buffer.maxRecords, so the sum never
-- passes it. Producers write only audit_capacity, and each locks only its shard's row.
-- Deletes write only audit_capacity_freed. So a chat change never waits on the drain, and
-- the drain never waits on a chat change. A shard's waiting records are queued less freed.
CREATE TABLE messaging.audit_capacity (
    shard            smallint PRIMARY KEY CHECK (shard >= 0 AND shard < 16),
    queued           bigint NOT NULL DEFAULT 0 CHECK (queued >= 0),
    -- Records refused over the bound, and the first refusal not yet reported. That refusal
    -- also notes the records waiting in every shard then, and the highest outbox id given,
    -- so the outage it starts counts the backlog before any of it drained.
    refused           bigint NOT NULL DEFAULT 0 CHECK (refused >= 0),
    first_refused_at  timestamptz,
    refused_backlog   bigint,
    refused_watermark bigint
);
INSERT INTO messaging.audit_capacity (shard) SELECT generate_series(0, 15);

-- What deletes freed, and the refusals that push-audit reported in sink.outage records.
CREATE TABLE messaging.audit_capacity_freed (
    shard              smallint PRIMARY KEY REFERENCES messaging.audit_capacity,
    freed              bigint NOT NULL DEFAULT 0 CHECK (freed >= 0),
    refusals_reported  bigint NOT NULL DEFAULT 0 CHECK (refusals_reported >= 0),
    reported_at        timestamptz
);
INSERT INTO messaging.audit_capacity_freed (shard) SELECT generate_series(0, 15);

-- The shard a row counts in. NULL for the trail's own records, which do not count, and for
-- rows queued before this migration.
ALTER TABLE messaging.audit_outbox ADD COLUMN capacity_shard smallint;

-- Every delete of counted rows frees their capacity once, whoever deletes them: the drain,
-- or an operator who removes a row by hand. TRUNCATE frees nothing; do not use it.
CREATE FUNCTION messaging.audit_outbox_freed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE messaging.audit_capacity_freed f SET freed = f.freed + g.rows
    FROM (SELECT capacity_shard, count(*) AS rows FROM gone
          WHERE capacity_shard IS NOT NULL GROUP BY capacity_shard) g
    WHERE f.shard = g.capacity_shard;
    RETURN NULL;
END
$$;
CREATE TRIGGER audit_outbox_freed AFTER DELETE ON messaging.audit_outbox
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT
    EXECUTE FUNCTION messaging.audit_outbox_freed();

-- Removes an outbox row that holds no valid record, as its owner, until push-audit can
-- move such rows aside. It counts the row as refused, so the next sink.outage record
-- states the gap. Returns whether the row existed.
CREATE FUNCTION messaging.audit_remove_unreadable(row_id bigint) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    counted smallint;
BEGIN
    DELETE FROM messaging.audit_outbox WHERE id = row_id RETURNING capacity_shard INTO counted;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    UPDATE messaging.audit_capacity c SET refused = c.refused + 1,
        first_refused_at = CASE WHEN c.refused = f.refusals_reported THEN clock_timestamp()
            ELSE least(coalesce(c.first_refused_at, clock_timestamp()), clock_timestamp()) END,
        refused_backlog = CASE WHEN c.refused = f.refusals_reported THEN
            (SELECT coalesce(sum(a.queued - b.freed), 0) FROM messaging.audit_capacity a
             JOIN messaging.audit_capacity_freed b ON b.shard = a.shard)
            ELSE c.refused_backlog END,
        refused_watermark = CASE WHEN c.refused = f.refusals_reported THEN coalesce(
            pg_sequence_last_value('messaging.audit_outbox_id_seq'), 0)
            ELSE c.refused_watermark END
    FROM messaging.audit_capacity_freed f
    WHERE c.shard = coalesce(counted, 0) AND f.shard = c.shard;
    RETURN true;
END
$$;
REVOKE ALL ON FUNCTION messaging.audit_remove_unreadable(bigint) FROM PUBLIC;

-- The open outage that push-audit noticed: since when, the rows waiting before it drained
-- any, and the highest outbox id then. refused and refused_since copy the refusals not yet
-- reported, for alerts.
ALTER TABLE messaging.audit_sink_state
    ADD COLUMN refused_since timestamptz,
    ADD COLUMN outage_since timestamptz,
    ADD COLUMN outage_buffered bigint CHECK (outage_buffered >= 0),
    ADD COLUMN outage_watermark bigint;
INSERT INTO messaging.audit_sink_state DEFAULT VALUES ON CONFLICT DO NOTHING;

-- The effective settings that message-svc or push-audit ran with (A2): each version once,
-- with its settings without secrets. current is the version recorded last; whoever changes
-- it queues an audit.config record in the same transaction.
CREATE TABLE messaging.audit_config_version (
    version       text PRIMARY KEY,
    settings      text NOT NULL,
    registered_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE messaging.audit_config_current (
    singleton  boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    version    text NOT NULL REFERENCES messaging.audit_config_version,
    changed_at timestamptz NOT NULL DEFAULT now()
);

-- The starts of push-audit that recorded archive.unverified: one note for each start, however
-- often its sessions fail and begin again.
CREATE TABLE messaging.audit_unverified_run (
    run         uuid PRIMARY KEY,
    recorded_at timestamptz NOT NULL DEFAULT now()
);
