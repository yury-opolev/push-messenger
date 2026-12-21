-- Fences the sweep that tells recorded conversations that audit is off
-- (docs/audit-trail.md). Each run with audit on starts a new generation; a sweep holds to
-- the generation it claimed and stops once another one starts. swept records that the
-- sweep of the generation finished.
ALTER TABLE messaging.audit_run
    ADD COLUMN generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN swept boolean NOT NULL DEFAULT false;

-- Before this column, a row with audit off was written only once the sweep finished.
UPDATE messaging.audit_run SET swept = NOT enabled;
