-- A delivery that changed projects without starting a run ends `done` too
-- (design/connect-repository.md, section 7: a GitHub `installation` event
-- that created projects or marked them Not connected). `done` no longer
-- needs a run; a run still needs `done`. Validated in the next migration.
SET LOCAL lock_timeout = '5s';

-- Old servers never end a delivery done without a run, so they don't rely on
-- this one either.
ALTER TABLE webhook_deliveries
    -- squawk-ignore ban-drop-constraint
    DROP CONSTRAINT webhook_deliveries_check;
ALTER TABLE webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_run_done CHECK (run_id IS NULL OR status = 'done') NOT VALID;
