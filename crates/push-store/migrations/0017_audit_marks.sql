-- What the audit trail remembers besides its records (docs/audit-trail.md). Nothing
-- writes these tables while audit is off.

-- New tables only, but their foreign keys take a lock on messaging.outgoing_action and
-- messaging.invite. Give up rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- The accounts whose deletion the trail has, so a replay of the deletion is not recorded
-- again. No foreign key: the mark outlives the chat rows.
CREATE TABLE messaging.audit_deleted_account (
    user_id   uuid PRIMARY KEY,
    marked_at timestamptz NOT NULL
);

-- The policy version that held each outgoing action, for the record of the owner's
-- decision. It goes with the action.
CREATE TABLE messaging.audit_held_action (
    action_id      uuid PRIMARY KEY
        REFERENCES messaging.outgoing_action ON DELETE CASCADE,
    policy_version text NOT NULL
);

-- The id that stands for an invite in the trail. The trail never holds the code.
CREATE TABLE messaging.audit_invite (
    code      text PRIMARY KEY REFERENCES messaging.invite ON DELETE CASCADE,
    invite_id uuid NOT NULL UNIQUE
);
