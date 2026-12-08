-- Validates the check the previous migration added, under a lock that
-- doesn't block writes.
SET LOCAL lock_timeout = '5s';

ALTER TABLE webhook_deliveries VALIDATE CONSTRAINT webhook_deliveries_run_done;
