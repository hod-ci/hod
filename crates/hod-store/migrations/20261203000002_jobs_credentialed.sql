-- A job that holds credentials in its run (a secret, an OIDC identity, or
-- push: outside pull requests) uses no cache: another job could have
-- written what it would restore (KIL-197). Set when the run is planned.
-- Jobs from before can't be told apart here (their grants are in the run's
-- pipeline IR), and a rerun reuses its job rows: they all count as
-- credentialed, so a rerun of one builds from scratch.
SET LOCAL lock_timeout = '5s';
ALTER TABLE jobs ADD COLUMN credentialed boolean NOT NULL DEFAULT true;
-- squawk-ignore ban-drop-default
ALTER TABLE jobs ALTER COLUMN credentialed DROP DEFAULT;
