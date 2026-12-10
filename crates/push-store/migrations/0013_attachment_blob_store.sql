-- Byte publication and metadata are deliberately separate. An unreferenced published
-- object is repairable after the grace period; incomplete PostgreSQL puts roll back.
CREATE TABLE messaging.attachment_blob_objects (
    id uuid PRIMARY KEY,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    size bigint NOT NULL CHECK (size >= 0)
);
CREATE TABLE messaging.attachment_blob_chunks (
    id uuid NOT NULL REFERENCES messaging.attachment_blob_objects(id) ON DELETE CASCADE,
    ordinal bigint NOT NULL CHECK (ordinal >= 0),
    data bytea NOT NULL,
    PRIMARY KEY (id, ordinal)
);
CREATE TABLE messaging.attachment_blob_records (
    id uuid PRIMARY KEY REFERENCES messaging.attachments(id) ON DELETE CASCADE,
    backend text NOT NULL CHECK (backend IN ('postgres', 'object-store')),
    object_id uuid NOT NULL UNIQUE,
    envelope text
);
CREATE TABLE messaging.attachment_blob_deletions (
    id uuid PRIMARY KEY,
    backend text NOT NULL CHECK (backend IN ('postgres', 'object-store')),
    enqueued_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    attempts integer NOT NULL DEFAULT 0,
    next_attempt timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease uuid,
    last_error text
);
CREATE INDEX attachment_blob_deletions_due ON messaging.attachment_blob_deletions(next_attempt);

-- A trigger covers *all* metadata deletion paths, including cascades and future callers.
CREATE FUNCTION messaging.enqueue_attachment_blob_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE record messaging.attachment_blob_records;
BEGIN
    SELECT * INTO record FROM messaging.attachment_blob_records WHERE id = OLD.id;
    IF FOUND THEN
        IF record.backend = 'postgres' THEN
            DELETE FROM messaging.attachment_blob_objects WHERE id = record.object_id;
        ELSE
            INSERT INTO messaging.attachment_blob_deletions(id, backend)
            VALUES (record.object_id, record.backend) ON CONFLICT DO NOTHING;
        END IF;
    END IF;
    RETURN OLD;
END;
$$;
CREATE TRIGGER attachment_blob_delete BEFORE DELETE ON messaging.attachments
FOR EACH ROW EXECUTE FUNCTION messaging.enqueue_attachment_blob_delete();
