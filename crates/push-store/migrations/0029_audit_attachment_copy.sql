-- The copy of an attachment's encrypted bytes for the audit trail (docs/audit-trail.md,
-- "Attachments"). Message-svc queues a row in the transaction that sends the message. The
-- sink writer copies the object, with a key it wraps again, into the locked archive and then
-- deletes the row. The byte garbage collector leaves an object alone while its row exists.
-- The row keeps what the copy needs, so it works after the attachment itself is deleted.
CREATE TABLE messaging.audit_attachment_copy (
    -- The object that holds the bytes, as in `attachment_blob_records`.
    object_id     uuid        PRIMARY KEY,
    attachment_id uuid        NOT NULL UNIQUE,
    -- Who sent it: the account whose data key can seal the copy's key, with `cryptoShred`.
    subject       uuid        NOT NULL,
    -- The day of the record that names the archive object.
    day           date        NOT NULL,
    -- The data key of the object, wrapped by the attachment key.
    envelope      text        NOT NULL,
    sha256        bytea       NOT NULL,
    queued_at     timestamptz NOT NULL,
    attempts      integer     NOT NULL DEFAULT 0,
    next_attempt  timestamptz NOT NULL
);

CREATE INDEX audit_attachment_copy_due ON messaging.audit_attachment_copy (next_attempt);
