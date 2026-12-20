-- The audit trail's side of the messaging schema (docs/audit-trail.md). Nothing writes
-- these tables while audit is off.

-- Records queued in the transaction of the chat change they describe. The sink writer
-- drains them in id order, and only rows whose xmin is older than every running
-- transaction, so a row that commits late is never skipped. No foreign keys: a record
-- outlives the chat rows it names.
CREATE TABLE messaging.audit_outbox (
    id              bigserial PRIMARY KEY,
    occurred_at     timestamptz NOT NULL,
    kind            text NOT NULL,
    conversation_id uuid,
    payload         jsonb NOT NULL,
    config_version  text NOT NULL
);

-- Whether a conversation's latest record was recorded, and since when. A conversation
-- without a row has never been recorded.
CREATE TABLE messaging.audit_conversation_state (
    conversation_id uuid PRIMARY KEY
        REFERENCES messaging.conversation ON DELETE CASCADE,
    recorded        boolean NOT NULL,
    since           timestamptz NOT NULL
);

-- A member's own choice to opt out of recording, or an owner's for an agent. The
-- settings decide whether it counts.
CREATE TABLE messaging.audit_opt_out (
    user_id    uuid PRIMARY KEY REFERENCES messaging.known_user,
    opted_out  boolean NOT NULL,
    changed_at timestamptz NOT NULL,
    changed_by uuid NOT NULL
);

-- The sink writer's heartbeat: one row. Sends in recorded conversations may be refused
-- with failClosed once healthy_until has passed.
CREATE TABLE messaging.audit_sink_state (
    singleton      boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    healthy_until  timestamptz,
    refused        bigint NOT NULL DEFAULT 0 CHECK (refused >= 0),
    updated_at     timestamptz NOT NULL DEFAULT now()
);
