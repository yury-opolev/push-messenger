-- Durable publication fences let repair race safely with an upload/migration stalled
-- beyond the grace period. A deleting generation can never become a live reference.
CREATE TABLE messaging.attachment_blob_intents (
    id uuid PRIMARY KEY,
    state text NOT NULL CHECK (state IN ('uploading','deleting')),
    expires_at timestamptz NOT NULL
);
CREATE TABLE messaging.attachment_blob_repair_cursors (
    backend text PRIMARY KEY,
    cutoff timestamptz NOT NULL,
    cursor text
);
