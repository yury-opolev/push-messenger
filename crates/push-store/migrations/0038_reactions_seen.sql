-- Up to which rev each person saw the reactions of a chat (docs/reactions.md). No row means
-- none seen.
-- Everyone starts at the present rev, so that nobody is told of the reactions from before
-- this migration.
-- author_id is the sender of the message, kept with the reaction so that the index finds the
-- reactions to one person's messages without reading those to everybody else's. The previous
-- version works with this schema and leaves author_id null in a new reaction, which is then not
-- listed as unseen. It does not start on the schema unless PUSH_RUN_MIGRATIONS=false: it does
-- not know migration 38.
-- ALTER TABLE locks message_reaction to the end, so reads of reactions wait too.
-- To reverse, run all three:
--   DROP TABLE messaging.reaction_seen;
--   ALTER TABLE messaging.message_reaction DROP COLUMN author_id;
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

ALTER TABLE messaging.message_reaction ADD COLUMN author_id uuid;

UPDATE messaging.message_reaction r SET author_id = m.sender_id
FROM messaging.message m WHERE (m.conversation_id, m.seq) = (r.conversation_id, r.seq);

CREATE INDEX message_reaction_by_author
    ON messaging.message_reaction (conversation_id, author_id, rev)
    WHERE emoji IS NOT NULL AND user_id <> author_id;
