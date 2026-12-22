-- File attachments (docs/attachments.md): the file side of an attachment row, and the kind of
-- each upload in the log of the quotas. kind is 1 for an image and 2 for a file; every row stored
-- before this migration is an image, which the default says, so the daily file bytes start at
-- zero. file_name is the cleaned name of a file, empty for an image. scan_state is 0 not scanned,
-- 1 pending, 2 clean, 3 quarantined; old rows were never scanned. upload_sha256 is the digest of
-- the bytes as uploaded, kept beside sha256 of the stored bytes when they differ (a re-encoded
-- image). Existing data does not change. A constant default on ADD COLUMN is a catalog change
-- only, and each CHECK is added NOT VALID and then validated, so no step holds a long exclusive
-- lock: validation takes a lock that lets reads and writes go on. The ALTERs take a short
-- exclusive lock: give up rather than queue behind long transactions. To reverse:
--   ALTER TABLE messaging.attachment_uploads DROP COLUMN kind;
--   ALTER TABLE messaging.attachments DROP COLUMN upload_sha256, DROP COLUMN scan_state,
--       DROP COLUMN file_name, DROP COLUMN kind;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.attachments
    ADD COLUMN kind smallint NOT NULL DEFAULT 1,
    ADD COLUMN file_name text NOT NULL DEFAULT '',
    ADD COLUMN scan_state smallint NOT NULL DEFAULT 0,
    ADD COLUMN upload_sha256 bytea;
ALTER TABLE messaging.attachments
    ADD CONSTRAINT attachments_kind_known CHECK (kind IN (1, 2)) NOT VALID,
    ADD CONSTRAINT attachments_scan_state_known CHECK (scan_state BETWEEN 0 AND 3) NOT VALID;
ALTER TABLE messaging.attachments VALIDATE CONSTRAINT attachments_kind_known;
ALTER TABLE messaging.attachments VALIDATE CONSTRAINT attachments_scan_state_known;

ALTER TABLE messaging.attachment_uploads
    ADD COLUMN kind smallint NOT NULL DEFAULT 1;
ALTER TABLE messaging.attachment_uploads
    ADD CONSTRAINT attachment_uploads_kind_known CHECK (kind IN (1, 2)) NOT VALID;
ALTER TABLE messaging.attachment_uploads VALIDATE CONSTRAINT attachment_uploads_kind_known;
