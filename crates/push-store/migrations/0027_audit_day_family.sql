-- How much of each finalized day belongs to each event family, in uncompressed bytes and
-- records. The sink writer fills it when it finalizes a day, and the status reads it to split
-- the archive's size by family. New table only, so message-svc is not affected.
CREATE TABLE messaging.audit_day_family (
    shard   integer NOT NULL,
    day     date    NOT NULL,
    -- The family's name in the settings (`messages`, `edits`), or `trail` for the trail's own kinds.
    family  text    NOT NULL,
    bytes   bigint  NOT NULL,
    records bigint  NOT NULL,
    PRIMARY KEY (shard, day, family)
);
