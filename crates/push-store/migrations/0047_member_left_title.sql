-- The title of a group when a member left it: a former member sees that one and no later one.
-- left_title_seq is the left_at_seq that the title belongs to. The previous version writes neither
-- column, so a title from an earlier leave does not count for a later one that it records.
-- Without a title that counts, a former member sees none. That is so for every leave from before
-- this migration.
-- Metadata only: the columns are nullable without a default, so no row is read or written. The
-- statement needs one brief ACCESS EXCLUSIVE lock. Give up rather than hold up every statement
-- that waits behind it; the migration runs again.
-- The previous version works with this schema. It does not start on it unless
-- PUSH_RUN_MIGRATIONS=false: it does not know this migration.
-- To reverse, run both:
--   ALTER TABLE messaging.conversation_member DROP COLUMN left_title, DROP COLUMN left_title_seq;
--   DELETE FROM public._sqlx_migrations WHERE version = 47;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.conversation_member
    ADD COLUMN left_title text,
    ADD COLUMN left_title_seq bigint;
