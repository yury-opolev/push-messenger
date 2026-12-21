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

-- A load of a day that is a loan already moves its end later, never earlier. It returns the end
-- that counts, or nothing for a day that is not a loan. The maintenance role gets this function
-- and no right on the table.
CREATE FUNCTION audit.extend_loan(target date, until timestamptz) RETURNS timestamptz
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
    UPDATE audit.loaded_day
       SET rehydrated_until = greatest(rehydrated_until, until)
     WHERE day = target AND rehydrated_until IS NOT NULL
 RETURNING rehydrated_until
$$;

REVOKE ALL ON FUNCTION audit.day_status(), audit.extend_loan(date, timestamptz) FROM PUBLIC;