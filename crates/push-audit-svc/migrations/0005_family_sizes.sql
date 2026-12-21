-- The size of the hot rows by kind, for the status and the quota. The maintenance role gets this
-- function and no right on the table.
CREATE FUNCTION audit.family_sizes()
RETURNS TABLE (kind text, bytes bigint, records bigint)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
    SELECT record.kind, sum(octet_length(record.line) + 1)::bigint, count(*)::bigint
      FROM audit.record record
     GROUP BY record.kind
$$;

REVOKE ALL ON FUNCTION audit.family_sizes() FROM PUBLIC;

