-- Loading a day replaces its contents, so lines that a fenced drainer fed late cannot stay.
-- Like the other partition functions it runs with the owner's rights and gives no table rights.
CREATE FUNCTION audit.reset_day(target date) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, audit AS $$
BEGIN
    DELETE FROM audit.loaded_day WHERE day = target;
    EXECUTE format('DROP TABLE IF EXISTS audit.%I', 'record_' || to_char(target, 'YYYYMMDD'));
    EXECUTE format(
        'CREATE TABLE audit.%I PARTITION OF audit.record FOR VALUES FROM (%L) TO (%L)',
        'record_' || to_char(target, 'YYYYMMDD'), target, target + 1);
END $$;

REVOKE ALL ON FUNCTION audit.reset_day(date) FROM PUBLIC;
