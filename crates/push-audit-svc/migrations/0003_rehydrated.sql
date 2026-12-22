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

-- Drops a loan only if its end has passed when the drop runs, so a loan that another load
-- extended in the meantime stays. The check and the drop are one statement of one transaction.
CREATE FUNCTION audit.drop_expired_loan(target date) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
DECLARE
    removed integer;
BEGIN
    DELETE FROM audit.loaded_day
     WHERE day = target AND rehydrated_until IS NOT NULL AND rehydrated_until <= now();
    GET DIAGNOSTICS removed = ROW_COUNT;
    IF removed = 0 THEN
        RETURN false;
    END IF;
    EXECUTE format('DROP TABLE IF EXISTS audit.%I', 'record_' || to_char(target, 'YYYYMMDD'));
    RETURN true;
END $$;

REVOKE ALL ON FUNCTION audit.day_status(), audit.extend_loan(date, timestamptz),
    audit.drop_expired_loan(date) FROM PUBLIC;