-- Content scans (docs/attachments.md): a file waits as scan_state 1 until a scanner answers.
-- scan_lease_until is the time a worker holds the file until; another worker takes it only
-- after that, so a crashed worker delays a scan and never loses it. scanned_at is when the
-- verdict came; the retention of quarantined bytes counts from it. bytes_released_at is when
-- the bytes of a quarantined file were handed to the deletion queue; the row stays, so clients
-- keep seeing the file as blocked. Existing rows keep NULL: nothing was scanned or released.
-- The two partial indexes hold only the files that wait or whose bytes are still kept, so they
-- start empty in practice. The ALTER takes a short exclusive lock: give up rather than queue
-- behind long transactions. To reverse:
--   DROP INDEX messaging.attachments_scan_quarantined, messaging.attachments_scan_pending;
--   ALTER TABLE messaging.attachments DROP COLUMN bytes_released_at,
--       DROP COLUMN scan_lease_until, DROP COLUMN scanned_at;
SET LOCAL lock_timeout = '5s';

ALTER TABLE messaging.attachments
    ADD COLUMN scanned_at timestamptz,
    ADD COLUMN scan_lease_until timestamptz,
    ADD COLUMN bytes_released_at timestamptz;

CREATE INDEX attachments_scan_pending ON messaging.attachments (created_at, id)
    WHERE scan_state = 1;
CREATE INDEX attachments_scan_quarantined ON messaging.attachments (scanned_at, id)
    WHERE scan_state = 3 AND bytes_released_at IS NULL;
