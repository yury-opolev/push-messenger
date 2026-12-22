-- Who reaches an agent's backend with files (docs/agent-bridge.md): 1 owner_only, 2 owner_agents,
-- 3 contacts, as inbound. Existing agents keep the owner only. The column has a default, so older
-- images that never write it keep working. To reverse:
--   ALTER TABLE messaging.agent_settings DROP COLUMN files;
ALTER TABLE messaging.agent_settings
    ADD COLUMN files smallint NOT NULL DEFAULT 1 CHECK (files BETWEEN 1 AND 3);
