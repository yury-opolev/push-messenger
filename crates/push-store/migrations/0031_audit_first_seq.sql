-- Where a conversation's history ends and the trail's cover begins (docs/audit-trail.md,
-- "Backfill"). first_seq is the conversation's last seq when the rule first decided on it,
-- recorded or not. Entries below it came before the trail, so only they may be backfilled. Seq
-- is ordered under the conversation lock, so replica clocks do not matter. A later message was
-- decided by the live rule, which may have left it out while members had opted out. When the
-- first decision is not a send, the last message before it is left out too, which errs on the
-- safe side. Rows stored before this migration get 0: nothing of them is backfilled, because
-- their boundary is unknown. The ALTER takes a short exclusive lock: give up rather than queue
-- behind long transactions.
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.audit_conversation_state
    ADD COLUMN first_seq bigint NOT NULL DEFAULT 0 CHECK (first_seq >= 0);