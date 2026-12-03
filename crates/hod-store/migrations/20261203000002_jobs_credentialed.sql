-- A job that holds credentials in its run (a secret, an OIDC identity, or
-- push: outside pull requests) uses no cache: another job could have
-- written what it would restore (KIL-197). Set when the run is planned.
SET LOCAL lock_timeout = '5s';
ALTER TABLE jobs ADD COLUMN credentialed boolean NOT NULL DEFAULT false;
