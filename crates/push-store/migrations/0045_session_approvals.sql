-- Whether the agent of a session worked without approvals when it sent a text to another agent of
-- its owner (docs/computers.md). Null for every other message.
-- Metadata only: the column is nullable without a default, so no row is read or written. The
-- statement needs one brief ACCESS EXCLUSIVE lock. Give up rather than hold up every statement
-- that waits behind it; the migration runs again.
-- The previous version works with this schema and leaves the column null. It does not start on it
-- unless PUSH_RUN_MIGRATIONS=false: it does not know this migration.
-- To reverse, run both:
--   ALTER TABLE messaging.message DROP COLUMN approvals_off;
--   DELETE FROM public._sqlx_migrations WHERE description = 'session approvals';
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.message ADD COLUMN approvals_off boolean;
