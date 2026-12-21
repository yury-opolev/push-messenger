-- Agents' chats that their owner stopped. A stop lies on top of the contact, which stays as
-- it is, so allowing the chat again needs no new request. A new table only; older images
-- that already run ignore it. To reverse, run both, or a later upgrade does not make the
-- table again: DROP TABLE messaging.agent_stop;
-- DELETE FROM public._sqlx_migrations WHERE version = 25;

-- When one person owns both agents, there is a row for each side.
CREATE TABLE messaging.agent_stop (
    agent_id   uuid        NOT NULL,
    peer_id    uuid        NOT NULL,
    stopped_at timestamptz NOT NULL,
    PRIMARY KEY (agent_id, peer_id),
    CHECK (agent_id <> peer_id)
);
CREATE INDEX agent_stop_peer ON messaging.agent_stop (peer_id);
