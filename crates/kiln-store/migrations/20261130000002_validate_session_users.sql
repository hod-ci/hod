-- Validates the constraints the users migration added to ui_sessions and
-- ui_login_codes, in a transaction of its own (CONTRIBUTING.md,
-- Migrations).
SET LOCAL lock_timeout = '5s';

ALTER TABLE ui_sessions VALIDATE CONSTRAINT ui_sessions_user_id_fkey;
ALTER TABLE ui_sessions VALIDATE CONSTRAINT ui_sessions_one_owner;
ALTER TABLE ui_login_codes VALIDATE CONSTRAINT ui_login_codes_user_id_fkey;
