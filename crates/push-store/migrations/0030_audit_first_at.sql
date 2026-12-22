-- Where a conversation's history ends and the trail's cover begins (docs/audit-trail.md,
-- "Backfill"). first_at is the time of the first evaluation of the rule for the conversation:
-- the server time of the message that triggered it, or the time of the change. Messages stored
-- before it came before the rule ever decided on the conversation, so only they may be
-- backfilled. A later message was decided by the live rule, which may have left it out while
-- members had opted out. Rows stored before this migration get -infinity: nothing of them is
-- backfilled, because their boundary is unknown. The ALTER takes a short exclusive lock: give
-- up rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.audit_conversation_state
    ADD COLUMN first_at timestamptz NOT NULL DEFAULT '-infinity';