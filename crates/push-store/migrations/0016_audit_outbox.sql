-- The audit trail's side of the messaging schema (docs/audit-trail.md). Nothing writes
-- these tables while audit is off.

-- New tables only, but their foreign keys take a lock on messaging.conversation and
-- messaging.known_user. Give up rather than queue behind long transactions and stall every
-- statement waiting behind this one.
SET LOCAL lock_timeout = '5s';

-- Records queued in the transaction of the chat change they describe. The sink writer
-- drains them in id order, and only rows whose xmin is older than every running
-- transaction, so a row that commits late is never skipped. No foreign keys: a record
-- outlives the chat rows it names.
CREATE TABLE messaging.audit_outbox (
    id              bigserial PRIMARY KEY,
    occurred_at     timestamptz NOT NULL,
    kind            text NOT NULL,
    conversation_id uuid,
    -- The record as canonical JSON text. Not jsonb: jsonb refuses \u0000, which a body may hold.
    payload         text NOT NULL,
    config_version  text NOT NULL
);

-- Whether a conversation is recorded, and since when. snapshot_due is set when it becomes
-- recorded; the next record queued lists the members and clears it. A conversation
-- without a row has never been recorded.
CREATE TABLE messaging.audit_conversation_state (
    conversation_id uuid PRIMARY KEY
        REFERENCES messaging.conversation ON DELETE CASCADE,
    recorded        boolean NOT NULL,
    snapshot_due    boolean NOT NULL,
    since           timestamptz NOT NULL
);

-- The messages that were recorded when they were sent. Their edits and deletes are
-- recorded; those of other messages are not, whatever the rule says later. captured_seq
-- is the seq of the latest revision written while audit was on with content full: the
-- message or an edit, whichever families are included. A delete or edit records the old
-- body only if it is that revision.
CREATE TABLE messaging.audit_message (
    message_id      uuid PRIMARY KEY,
    conversation_id uuid NOT NULL REFERENCES messaging.conversation ON DELETE CASCADE,
    captured_seq    bigint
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
