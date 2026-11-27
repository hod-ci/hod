-- A job that runs alone on its runner (docs/design/secrets.md, phase S5): a
-- job with secrets that may run on the host executor, where every job of the
-- runner shares one OS user. Dispatch gives a runner such a job only when it
-- holds no other, and no other job while it holds one.
SET LOCAL lock_timeout = '5s';

ALTER TABLE jobs ADD COLUMN alone boolean NOT NULL DEFAULT false;
