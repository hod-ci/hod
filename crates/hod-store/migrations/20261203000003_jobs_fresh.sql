-- A job with `fresh: true` builds from scratch: no cache, as for a job
-- that holds credentials (KIL-197). Set when the run is planned.
SET LOCAL lock_timeout = '5s';
ALTER TABLE jobs ADD COLUMN fresh boolean NOT NULL DEFAULT false;
