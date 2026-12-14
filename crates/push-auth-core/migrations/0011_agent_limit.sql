ALTER TABLE auth.user_account
    ADD COLUMN agent_limit integer NULL CHECK (agent_limit BETWEEN 0 AND 100);
