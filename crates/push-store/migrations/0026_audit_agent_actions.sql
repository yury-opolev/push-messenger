-- Agent action records (docs/audit-trail.md, "Agent actions").

-- New tables only, but the foreign key takes a lock on messaging.agent_owner. Give up rather
-- than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The batches of agent actions that were queued, so a batch sent again is answered and not
-- recorded twice. A claim is forgotten after a day: the client sends a batch again within
-- minutes. No foreign key, so a deleted agent's claims go with the next prune.
CREATE TABLE messaging.audit_agent_batch (
    agent_id uuid        NOT NULL,
    batch_id uuid        NOT NULL,
    at       timestamptz NOT NULL,
    PRIMARY KEY (agent_id, batch_id)
);

CREATE INDEX audit_agent_batch_at ON messaging.audit_agent_batch (at);

-- The software each agent's bridge last reported, for the status of audit support.
CREATE TABLE messaging.audit_agent_client (
    agent_id        uuid PRIMARY KEY
        REFERENCES messaging.agent_owner (agent_user_id) ON DELETE CASCADE,
    bridge_version  text        NOT NULL,
    tray_version    text        NOT NULL,
    backend_name    text        NOT NULL,
    backend_version text        NOT NULL,
    reported_at     timestamptz NOT NULL
);
