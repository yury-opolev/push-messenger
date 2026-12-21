-- The audit trail's hot store: recent records for fast export, in its own database.
-- The archive stays the record; this schema is a cache that can be dropped and rebuilt.
CREATE SCHEMA IF NOT EXISTS audit;

CREATE TABLE audit.record (
    day             date        NOT NULL,
    shard           integer     NOT NULL,
    seq             bigint      NOT NULL,
    record_id       uuid        NOT NULL,
    conversation_id uuid,
    actor_id        uuid        NOT NULL,
    kind            text        NOT NULL,
    occurred_at     timestamptz NOT NULL,
    members         uuid[],
    -- The chained JSONL line as the archive holds it, so hot and archive output match.
    line            text        NOT NULL,
    PRIMARY KEY (day, record_id)
) PARTITION BY RANGE (day);

CREATE INDEX record_conversation ON audit.record (conversation_id, day, shard, seq);
CREATE INDEX record_actor ON audit.record (actor_id, day);
CREATE INDEX record_members ON audit.record USING gin (members);

-- A row means: this day was loaded whole from its verified manifest.
CREATE TABLE audit.loaded_day (
    day       date        NOT NULL,
    shard     integer     NOT NULL,
    manifest  text        NOT NULL,
    records   bigint      NOT NULL,
    loaded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (day, shard)
);

-- Only a table's owner may create or drop its partitions, so the maintenance role gets
-- these functions and no rights on the tables.
CREATE FUNCTION audit.create_day(target date) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
BEGIN
    EXECUTE format(
        'CREATE TABLE IF NOT EXISTS audit.%I PARTITION OF audit.record FOR VALUES FROM (%L) TO (%L)',
        'record_' || to_char(target, 'YYYYMMDD'), target, target + 1);
END $$;

CREATE FUNCTION audit.drop_day(target date) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM audit.loaded_day WHERE day = target) THEN
        RAISE EXCEPTION 'day % was not loaded from its manifest', target
            USING ERRCODE = 'check_violation';
    END IF;
    DELETE FROM audit.loaded_day WHERE day = target;
    EXECUTE format('DROP TABLE IF EXISTS audit.%I', 'record_' || to_char(target, 'YYYYMMDD'));
END $$;

CREATE FUNCTION audit.day_status()
RETURNS TABLE (day date, bytes bigint, manifest text)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
    SELECT to_date(substr(child.relname, 8), 'YYYYMMDD'),
           pg_total_relation_size(child.oid),
           (SELECT loaded.manifest FROM audit.loaded_day loaded
             WHERE loaded.day = to_date(substr(child.relname, 8), 'YYYYMMDD') LIMIT 1)
      FROM pg_inherits link
      JOIN pg_class child ON child.oid = link.inhrelid
     WHERE link.inhparent = 'audit.record'::regclass
     ORDER BY 1
$$;

REVOKE ALL ON FUNCTION audit.create_day(date), audit.drop_day(date), audit.day_status()
    FROM PUBLIC;
