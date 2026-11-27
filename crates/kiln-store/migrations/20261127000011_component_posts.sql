-- Step components' `post:` (docs/design/components.md, section 6): a job
-- whose post fails ends with `post`, and posts run past the job's own
-- timeout, so the lease watcher gives a job `post_ms` more before it
-- counts as overdue.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('post', 'failure');

ALTER TABLE jobs ADD COLUMN post_ms bigint NOT NULL DEFAULT 0 CHECK (post_ms >= 0);
