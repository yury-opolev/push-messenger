-- Emoji reactions (docs/reactions.md). message_reaction holds the latest state of each
-- person's reaction to each message; a removed one stays with a null emoji, so that a device
-- that was away hears of the removal. rev counts the changes of a conversation, apart from
-- the seq of the log. reaction_change remembers the changes made lately: it answers a retry
-- and counts the reactions between agents. Rows older than 7 days are deleted by the next
-- change in the same conversation.
-- New tables only; existing data does not change. The previous version works with this schema,
-- but it does not start on it unless PUSH_RUN_MIGRATIONS=false: it does not know migration 37.
-- A message it deletes keeps its rows here, so every read skips deleted messages.
-- To reverse, run both, or the previous version does not start and a later upgrade does not
-- make the tables again. All reactions are lost:
--   DROP TABLE messaging.reaction_change, messaging.message_reaction, messaging.reaction_rev;
--   DELETE FROM public._sqlx_migrations WHERE version = 37;
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.reaction_rev (
    conversation_id uuid PRIMARY KEY REFERENCES messaging.conversation (conversation_id),
    last_rev bigint NOT NULL CHECK (last_rev >= 1)
);

CREATE TABLE messaging.message_reaction (
    conversation_id uuid NOT NULL,
    seq bigint NOT NULL,
    user_id uuid NOT NULL REFERENCES messaging.known_user (user_id),
    -- Null: the reaction was removed.
    emoji text CHECK (octet_length(emoji) BETWEEN 1 AND 64),
    rev bigint NOT NULL CHECK (rev >= 1),
    PRIMARY KEY (conversation_id, seq, user_id),
    UNIQUE (conversation_id, rev),
    FOREIGN KEY (conversation_id, seq) REFERENCES messaging.message (conversation_id, seq)
);

CREATE TABLE messaging.reaction_change (
    conversation_id uuid NOT NULL REFERENCES messaging.conversation (conversation_id),
    user_id uuid NOT NULL REFERENCES messaging.known_user (user_id),
    change_id uuid NOT NULL,
    -- The message the change was made to: the same id with another one is no retry.
    message_id uuid NOT NULL,
    changed_at timestamptz NOT NULL,
    PRIMARY KEY (conversation_id, user_id, change_id)
);
CREATE INDEX reaction_change_by_time
    ON messaging.reaction_change (conversation_id, changed_at DESC);
