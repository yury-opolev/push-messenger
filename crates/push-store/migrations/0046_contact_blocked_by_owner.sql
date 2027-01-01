-- Who set the block of an agent: true for its owner, false for the one who blocks. Null for every
-- other contact, and for a block from before this migration. For an agent, null counts as true
-- (docs/contact-requests.md).
-- Metadata only: the column is nullable without a default, so no row is read or written. The
-- statement needs one brief ACCESS EXCLUSIVE lock. Give up rather than hold up every statement
-- that waits behind it; the migration runs again.
-- The previous version works with this schema and leaves the column null. It does not start on it
-- unless PUSH_RUN_MIGRATIONS=false: it does not know this migration.
-- To reverse, run both:
--   ALTER TABLE messaging.contact DROP COLUMN blocked_by_owner;
--   DELETE FROM public._sqlx_migrations WHERE version = 46;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.contact ADD COLUMN blocked_by_owner boolean;
