-- Refused contact requests and the pause of their sender (docs/contact-requests.md).
-- A request that cannot succeed is refused at once now and is no longer stored as waiting. The
-- service removes the ones that an earlier version stored in its sweep, within a minute of its
-- start. The index lets the sweep find the waiting requests without reading every contact.
-- The previous version works with this schema. It does not start on the schema unless
-- PUSH_RUN_MIGRATIONS=false: it does not know migration 40. messaging.refused_request is no
-- longer used. It stays, because replicas of the previous version write to it during an update.
-- To reverse, run all four:
--   DROP TABLE messaging.contact_refusal;
--   DROP TABLE messaging.contact_request_pause;
--   DROP INDEX messaging.contact_waiting_out;
--   DELETE FROM public._sqlx_migrations WHERE version = 40;
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.contact_refusal (
    refusal_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sender_id  uuid NOT NULL REFERENCES messaging.known_user (user_id),
    refused_at timestamptz NOT NULL
);

CREATE INDEX contact_refusal_by_sender ON messaging.contact_refusal (sender_id, refused_at);
CREATE INDEX contact_refusal_by_time ON messaging.contact_refusal (refused_at);

CREATE TABLE messaging.contact_request_pause (
    sender_id    uuid PRIMARY KEY REFERENCES messaging.known_user (user_id),
    paused_until timestamptz NOT NULL
);

CREATE INDEX contact_waiting_out ON messaging.contact (owner_id, peer_id) WHERE state = 1;
