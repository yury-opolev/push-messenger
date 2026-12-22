-- Erasure by crypto-shredding, and the expiry of the hot rows of a subject.
-- A data key seals the payloads of one account for one month. Deleting its row makes those
-- payloads unreadable; the chain keeps verifying because it hashes the ciphertext.
CREATE TABLE audit.data_key (
    subject    uuid        NOT NULL,
    -- The first day of the month of the records the key seals.
    month      date        NOT NULL,
    -- A key made after a destruction has the next generation.
    generation integer     NOT NULL,
    -- The data key wrapped by the trail key, as JSON.
    wrapped    text        NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (subject, month, generation)
);

-- What was destroyed and why. A row stays after its key is gone, as the proof.
CREATE TABLE audit.key_destruction (
    subject      uuid        NOT NULL,
    month        date        NOT NULL,
    generation   integer     NOT NULL,
    destroyed_at timestamptz NOT NULL DEFAULT now(),
    reason       text        NOT NULL,
    -- Set once the keys.destroyed record is queued in the trail.
    recorded_at  timestamptz,
    PRIMARY KEY (subject, month, generation)
);

CREATE INDEX key_destruction_unrecorded ON audit.key_destruction (subject) WHERE recorded_at IS NULL;

-- Deletes the hot rows of a subject before a day. The maintenance role gets this function and
-- no right on the table.
CREATE FUNCTION audit.expire_subject(target uuid, before date) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
DECLARE
    removed bigint;
BEGIN
    DELETE FROM audit.record WHERE actor_id = target AND day < before;
    GET DIAGNOSTICS removed = ROW_COUNT;
    RETURN removed;
END $$;

REVOKE ALL ON FUNCTION audit.expire_subject(uuid, date) FROM PUBLIC;
