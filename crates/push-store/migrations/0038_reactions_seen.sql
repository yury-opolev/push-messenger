-- Up to which rev each person saw the reactions of a chat (docs/reactions.md). No row means
-- none seen.
-- A new table only. Everyone starts at the present rev, so that nobody is told of the
-- reactions from before this migration. The previous version works with this schema, but it
-- does not start on it unless PUSH_RUN_MIGRATIONS=false: it does not know migration 38.
-- To reverse, run both:
--   DROP TABLE messaging.reaction_seen;
--   DELETE FROM public._sqlx_migrations WHERE version = 38;
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.reaction_seen (
    conversation_id uuid NOT NULL REFERENCES messaging.conversation (conversation_id),
    user_id uuid NOT NULL REFERENCES messaging.known_user (user_id),
    seen_rev bigint NOT NULL CHECK (seen_rev >= 1),
    PRIMARY KEY (conversation_id, user_id)
);

INSERT INTO messaging.reaction_seen (conversation_id, user_id, seen_rev)
SELECT conversation_id, m.user_id, r.last_rev
FROM messaging.conversation_member m JOIN messaging.reaction_rev r USING (conversation_id);
