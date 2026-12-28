-- Whether a call was audio or video (docs/calls.md): 'video' when it was started as a video call
-- or a camera was on during it. The calls from before this migration are audio.
-- A constant default does not rewrite the table. The previous version works with this schema: a
-- row that it writes gets the default. It does not start on the schema unless
-- PUSH_RUN_MIGRATIONS=false: it does not know migration 39.
-- To reverse, run both:
--   ALTER TABLE messaging.call_history DROP COLUMN media;
--   DELETE FROM public._sqlx_migrations WHERE version = 39;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.call_history
    ADD COLUMN media text NOT NULL DEFAULT 'audio' CHECK (media IN ('audio', 'video'));
