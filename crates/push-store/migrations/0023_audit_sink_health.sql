-- The sink writer's heartbeat, the bound of the outbox and the trail's own records
-- (docs/audit-trail.md).

-- New columns only, but the ALTER takes a short exclusive lock on the state row. Give up
-- rather than queue behind long transactions.
SET LOCAL lock_timeout = '5s';

-- outbox_floor: the lowest outbox id that may still wait, which push-audit keeps current.
-- message-svc estimates the rows waiting as its new id minus the floor, less the ids that
-- refused records used. refused_since: the first refusal of the current outage.
-- outage_since and outage_buffered: when push-audit found its heartbeat stale, and how many
-- rows waited then. config_version: the settings of the last audit.config record.
ALTER TABLE messaging.audit_sink_state
    ADD COLUMN outbox_floor bigint,
    ADD COLUMN refused_since timestamptz,
    ADD COLUMN outage_since timestamptz,
    ADD COLUMN outage_buffered bigint CHECK (outage_buffered >= 0),
    ADD COLUMN config_version text;

-- The one row, with the floor of the outbox as it is now. Without it, message-svc would
-- count every id ever given as waiting.
INSERT INTO messaging.audit_sink_state (outbox_floor)
SELECT coalesce(
    (SELECT min(id) FROM messaging.audit_outbox),
    (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END
     FROM messaging.audit_outbox_id_seq))
ON CONFLICT (singleton) DO UPDATE SET outbox_floor = EXCLUDED.outbox_floor;
