-- A browser that keeps its refresh token in a protected cookie (docs/browser-sessions.md).
ALTER TABLE auth.device
    -- When the person signed in for a cookie session, in seconds since the Unix epoch. Null
    -- for every other device. The longest life of the session counts from here.
    ADD COLUMN cookie_signed_in_at bigint;
