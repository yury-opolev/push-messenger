-- What counts toward the upload limits of a user besides a stored upload. counts_as_upload says
-- whether a row is an upload of its own in the limit per hour: it is not for the bytes of one
-- chunk of a resumable upload, whose session counted when it opened. retry_of names the session of
-- a chunk that did not arrive whole: once the chunk is stored, its earlier tries count no more.
-- Each row lives for 24 hours, as before.
-- Metadata only: a constant default and a nullable column, so no row is read or written. The
-- statement needs one brief ACCESS EXCLUSIVE lock. Give up rather than hold up every statement
-- that waits behind it; the migration runs again.
-- The previous version works with this schema: its rows count as uploads. It does not start on it
-- unless PUSH_RUN_MIGRATIONS=false: it does not know this migration.
-- To reverse, run both:
--   ALTER TABLE messaging.attachment_uploads DROP COLUMN counts_as_upload, DROP COLUMN retry_of;
--   DELETE FROM public._sqlx_migrations WHERE version = 48;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.attachment_uploads
    ADD COLUMN counts_as_upload boolean NOT NULL DEFAULT true,
    ADD COLUMN retry_of uuid;
