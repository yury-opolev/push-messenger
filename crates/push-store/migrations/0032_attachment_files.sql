-- File attachments (docs/attachments.md): the file side of an attachment row. kind is 1 for an
-- image and 2 for a file; every row stored before this migration is an image, which the default
-- says. file_name is the cleaned name of a file, empty for an image. scan_state is 0 not scanned,
-- 1 pending, 2 clean, 3 quarantined; old rows were never scanned. upload_sha256 is the digest of
-- the bytes as uploaded, kept beside sha256 of the stored bytes when they differ (a re-encoded
-- image). Existing data does not change, and no row is rewritten: a constant default on ADD
-- COLUMN is a catalog change only. The ALTER takes a short exclusive lock: give up rather than
-- queue behind long transactions. To reverse:
--   ALTER TABLE messaging.attachments DROP COLUMN upload_sha256, DROP COLUMN scan_state,
--       DROP COLUMN file_name, DROP COLUMN kind;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.attachments
    ADD COLUMN kind smallint NOT NULL DEFAULT 1 CHECK (kind IN (1, 2)),
    ADD COLUMN file_name text NOT NULL DEFAULT '',
    ADD COLUMN scan_state smallint NOT NULL DEFAULT 0 CHECK (scan_state BETWEEN 0 AND 3),
    ADD COLUMN upload_sha256 bytea;
