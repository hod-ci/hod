-- Releasing stored secrets to jobs (docs/design/secrets.md, section 5).
-- A job that is granted a secret it can't have (missing, denied by its
-- rule, or a fork's run) fails with `secret`; and the audit trail says which
-- attempt of the job each release went to, since a retried job keeps its row.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('secret', 'failure');

-- Nothing wrote secret_releases before this migration; the default only
-- keeps the column safe to add. The server always sets it.
ALTER TABLE secret_releases ADD COLUMN attempt integer NOT NULL DEFAULT 1 CHECK (attempt >= 1);
