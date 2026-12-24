-- Web push subscriptions: the address and the keys with which a push service delivers a
-- notification to the browser of one device while the web app is closed. One row for each
-- device; the owner is the user of member_device. An endpoint is one browser, so it belongs to
-- one device only. who_key is made by the server: it keys the hash of the caller's id in a
-- notification. endpoint, p256dh, auth and who_key are secrets of the device.
-- renewed_at is set each time the app starts; a row that is not renewed for 30 days is ignored
-- and then deleted. Revoking the device or deleting the account deletes the row.
-- A new table only; existing data does not change. To reverse:
--   DROP TABLE messaging.push_subscription;
SET LOCAL lock_timeout = '5s';

CREATE TABLE messaging.push_subscription (
    device_id uuid PRIMARY KEY REFERENCES messaging.member_device (device_id) ON DELETE CASCADE,
    -- The length keeps an address well below the largest entry of an index.
    endpoint text NOT NULL UNIQUE CHECK (octet_length(endpoint) BETWEEN 1 AND 2048),
    p256dh bytea NOT NULL CHECK (octet_length(p256dh) = 65),
    auth bytea NOT NULL CHECK (octet_length(auth) = 16),
    who_key bytea NOT NULL CHECK (octet_length(who_key) = 32),
    calls boolean NOT NULL,
    missed_calls boolean NOT NULL,
    messages boolean NOT NULL,
    renewed_at timestamptz NOT NULL
);
CREATE INDEX push_subscription_by_renewal ON messaging.push_subscription (renewed_at);
