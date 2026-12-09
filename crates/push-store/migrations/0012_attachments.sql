-- Image attachments (spec docs/superpowers/specs/2026-12-09-image-attachments-design.md §3):
-- uploads and their bytes, kept apart from messages, and the upload log of the quotas.
-- An upload is unclaimed (conversation, message, ordinal and claimed_at null) until a send
-- claims it; unclaimed uploads are deleted 24 hours after they were created. The bytes live
-- only in attachment_data, so metadata reads never touch them. New tables only: no existing
-- data changes. To reverse:
--   DROP TABLE messaging.attachment_uploads; DROP TABLE messaging.attachment_data;
--   DROP TABLE messaging.attachments;

CREATE TABLE messaging.attachments (
    id              uuid PRIMARY KEY,
    uploader_id     uuid NOT NULL REFERENCES messaging.known_user (user_id),
    conversation_id uuid,
    message_id      uuid,
    -- The position within the message, from 0.
    ordinal         smallint CHECK (ordinal >= 0),
    media_type      text NOT NULL,
    size            bigint NOT NULL CHECK (size >= 0),
    width           integer NOT NULL CHECK (width >= 0),
    height          integer NOT NULL CHECK (height >= 0),
    sha256          bytea NOT NULL,
    thumbnail       bytea NOT NULL,
    created_at      timestamptz NOT NULL,
    claimed_at      timestamptz,
    CHECK ((message_id IS NULL) = (claimed_at IS NULL)
           AND (message_id IS NULL) = (conversation_id IS NULL)
           AND (message_id IS NULL) = (ordinal IS NULL))
);
-- A message's attachments in order (Deliver, history, links, message deletes).
CREATE UNIQUE INDEX attachments_by_message ON messaging.attachments (message_id, ordinal);
-- A deleted user's uploads.
CREATE INDEX attachments_by_uploader ON messaging.attachments (uploader_id);
-- Garbage collection of unclaimed uploads.
CREATE INDEX attachments_unclaimed ON messaging.attachments (created_at)
    WHERE claimed_at IS NULL;

CREATE TABLE messaging.attachment_data (
    id   uuid PRIMARY KEY REFERENCES messaging.attachments (id) ON DELETE CASCADE,
    data bytea NOT NULL
);

-- Received bytes per upload, for the rolling quotas; deleting an upload keeps its row.
-- Rows older than 24 hours are deleted.
CREATE TABLE messaging.attachment_uploads (
    user_id uuid NOT NULL REFERENCES messaging.known_user (user_id),
    at      timestamptz NOT NULL,
    bytes   bigint NOT NULL CHECK (bytes >= 0)
);
CREATE INDEX attachment_uploads_by_user ON messaging.attachment_uploads (user_id, at);
-- Garbage collection of old rows.
CREATE INDEX attachment_uploads_at ON messaging.attachment_uploads (at);
