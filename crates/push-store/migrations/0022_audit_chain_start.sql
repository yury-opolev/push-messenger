-- Where each shard's chain starts (docs/audit-trail.md).

-- A new table only. Give up rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The first day of a shard's chain and the genesis it links to. The first drainer records
-- it under the lease before it chains any record, so a later drainer starts the chain on
-- the same day. A staged part of an earlier day is a late upload, not part of the chain.
CREATE TABLE messaging.audit_chain_start (
    shard      integer PRIMARY KEY CHECK (shard >= 0),
    day        date NOT NULL,
    genesis    text NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    started_at timestamptz NOT NULL DEFAULT now()
);
