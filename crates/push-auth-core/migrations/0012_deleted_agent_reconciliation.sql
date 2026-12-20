-- The worker may read only verified disabled agent IDs and their immutable owners.
CREATE INDEX user_account_deleted_agents ON auth.user_account (user_id)
    WHERE kind = 'agent' AND disabled_at IS NOT NULL AND email_verified_at IS NOT NULL;

CREATE FUNCTION auth.deleted_agents_after(after_user uuid, batch integer)
RETURNS TABLE (user_id uuid, owner_user_id uuid)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT account.user_id, account.owner_user_id
    FROM auth.user_account AS account
    WHERE account.kind = 'agent' AND account.disabled_at IS NOT NULL
      AND account.email_verified_at IS NOT NULL
      AND (after_user IS NULL OR account.user_id > after_user)
    ORDER BY account.user_id
    LIMIT greatest(0, least(coalesce(batch, 0), 100))
$$;

REVOKE ALL ON FUNCTION auth.deleted_agents_after(uuid, integer) FROM PUBLIC;
