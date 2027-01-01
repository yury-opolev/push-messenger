-- What a device wants to hear of the person's own sessions (docs/web-push.md). NULL means that
-- nobody chose yet: then questions and ends of work go by messages, and each message of a session
-- is off. knows_session_kinds says whether the app that subscribed last sent such a choice; NULL
-- counts as no. An app that does not know the kinds of a session gets them as messages.
-- Metadata only: nullable columns without a default, so no row is read or written. The statement
-- needs one brief ACCESS EXCLUSIVE lock. Give up rather than hold up every statement that waits
-- behind it; the migration runs again.
-- The previous version works with this schema: it leaves the new columns as they are. It does not
-- start on it unless PUSH_RUN_MIGRATIONS=false: it does not know this migration.
-- To reverse, run both:
--   ALTER TABLE messaging.push_subscription DROP COLUMN session_questions,
--       DROP COLUMN session_finished, DROP COLUMN session_messages,
--       DROP COLUMN knows_session_kinds;
--   DELETE FROM public._sqlx_migrations WHERE version = 49;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.push_subscription
    ADD COLUMN session_questions boolean,
    ADD COLUMN session_finished boolean,
    ADD COLUMN session_messages boolean,
    ADD COLUMN knows_session_kinds boolean;
