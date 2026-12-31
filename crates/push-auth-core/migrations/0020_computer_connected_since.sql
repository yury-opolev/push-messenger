-- Since when a computer is connected without a break. A text that one of its sessions sent before
-- does not count as one of a session any more (docs/computers.md).
-- A computer that is here already starts with the time of this migration: whether it was
-- disconnected before is not known.
-- The default is one constant for all rows, so no row is rewritten. The statements need a brief
-- ACCESS EXCLUSIVE lock. Give up rather than hold up every sign-in behind a long transaction; the
-- migration runs again.
-- The trigger sets the time, so the previous version does it right too during a rolling update. It
-- does not start on this schema unless PUSH_RUN_MIGRATIONS=false.
SET LOCAL lock_timeout = '5s';

ALTER TABLE auth.computer ADD COLUMN connected_since timestamptz NOT NULL DEFAULT now();

CREATE FUNCTION auth.computer_connected_again()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    NEW.connected_since := clock_timestamp();
    RETURN NEW;
END;
$$;

CREATE TRIGGER computer_connected_again BEFORE UPDATE ON auth.computer
    FOR EACH ROW WHEN (OLD.ended_at IS NOT NULL AND NEW.ended_at IS NULL)
    EXECUTE FUNCTION auth.computer_connected_again();
