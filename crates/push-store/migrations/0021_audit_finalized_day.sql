-- PostgreSQL decides which manifest of a day counts (docs/audit-trail.md).

-- New tables only. Give up rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The finalized days. A drainer writes the day's objects and its manifest to the archive
-- under its own generation, then inserts the row here while it holds the lease. Only the
-- manifest whose hash is in the row counts; a manifest of a former drainer is ignored.
-- parts lists the staged parts the manifest holds.
CREATE TABLE messaging.audit_finalized_day (
    shard         integer NOT NULL CHECK (shard >= 0),
    day           date NOT NULL,
    manifest_hash text NOT NULL,
    generation    bigint NOT NULL CHECK (generation > 0),
    parts         text[] NOT NULL,
    finalized_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (shard, day)
);

-- The staged parts whose outbox rows were deleted, for days not finalized yet. A day cannot
-- be finalized without a part listed here. The rows of a day go when the day is finalized.
CREATE TABLE messaging.audit_acked_part (
    shard      integer NOT NULL CHECK (shard >= 0),
    day        date NOT NULL,
    part       text NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    acked_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (shard, day, part)
);
