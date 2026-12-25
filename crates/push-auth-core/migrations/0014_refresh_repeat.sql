-- A renewal that is sent twice gets the same refresh token (docs/token-renewal.md).
ALTER TABLE auth.refresh_token
    -- The request that rotated this token, and the salt its successor was made with. The
    -- successor cannot be made from them without this token, of which only the hash is
    -- stored. Both are null when the client sent no request id.
    ADD COLUMN rotation_request_id uuid,
    ADD COLUMN rotation_salt bytea CHECK (length(rotation_salt) = 32),
    ADD CONSTRAINT rotation_request_whole
        CHECK ((rotation_request_id IS NULL) = (rotation_salt IS NULL));
