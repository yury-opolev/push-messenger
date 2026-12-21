-- A day loaded back from the archive on request is a loan: it stays until this time, then the
-- keeper drops it. A day that the keeper loaded for its own window has no such time.
ALTER TABLE audit.loaded_day ADD COLUMN rehydrated_until timestamptz;

DROP FUNCTION audit.day_status();

CREATE FUNCTION audit.day_status()
RETURNS TABLE (day date, bytes bigint, manifest text, rehydrated_until timestamptz)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
    SELECT to_date(substr(child.relname, 8), 'YYYYMMDD'),
           pg_total_relation_size(child.oid),
           loaded.manifest,
           loaded.rehydrated_until
      FROM pg_inherits link
      JOIN pg_class child ON child.oid = link.inhrelid
      LEFT JOIN audit.loaded_day loaded
        ON loaded.day = to_date(substr(child.relname, 8), 'YYYYMMDD')
     WHERE link.inhparent = 'audit.record'::regclass
     ORDER BY 1
$$;

REVOKE ALL ON FUNCTION audit.day_status() FROM PUBLIC;