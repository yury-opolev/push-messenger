-- Resumable file uploads (docs/attachments.md): a session declares the size and the SHA-256 of
-- a file and takes it in chunks of one fixed size, in order. Each chunk is a staged object in
-- the byte store; its row holds the reference to it, as attachment_blob_records does. An open
-- session counts its declared size against the storage of its user until it is completed,
-- aborted or expired. Closing a session queues its chunk objects in attachment_blob_deletions.
-- New tables only; existing data does not change. To reverse:
--   DROP TABLE messaging.attachment_upload_chunks; DROP TABLE messaging.attachment_upload_sessions;
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.attachment_upload_sessions (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL,
    declared_size bigint NOT NULL CHECK (declared_size > 0),
    sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32),
    chunk_size bigint NOT NULL CHECK (chunk_size > 0),
    file_name text NOT NULL,
    declared_type text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX attachment_upload_sessions_by_user ON messaging.attachment_upload_sessions (user_id);
CREATE INDEX attachment_upload_sessions_by_expiry ON messaging.attachment_upload_sessions (expires_at);

CREATE TABLE messaging.attachment_upload_chunks (
    session_id uuid NOT NULL REFERENCES messaging.attachment_upload_sessions(id) ON DELETE CASCADE,
    chunk_index integer NOT NULL CHECK (chunk_index >= 0),
    size bigint NOT NULL CHECK (size > 0),
    sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32),
    backend text NOT NULL CHECK (backend IN ('postgres', 'object-store')),
    object_id uuid NOT NULL UNIQUE,
    envelope text,
    PRIMARY KEY (session_id, chunk_index)
);
