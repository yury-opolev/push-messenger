-- Give up rather than hold up every sign-in behind a long transaction; the migration runs again.
SET LOCAL lock_timeout = '5s';

-- When the person was last signed out everywhere, in seconds since the Unix epoch. What was issued
-- up to then opens nothing. Null for an account that never was. The column has no default, so no
-- row is rewritten, and a replica of the previous version works on without it.
ALTER TABLE auth.user_account ADD COLUMN signed_out_at bigint;
