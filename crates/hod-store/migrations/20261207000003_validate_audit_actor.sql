-- Validates the audit log's actor check that ..._02 widened, in a
-- transaction of its own (CONTRIBUTING.md, Migrations).
SET LOCAL lock_timeout = '5s';

ALTER TABLE audit_events VALIDATE CONSTRAINT audit_events_actor_kind_check;
