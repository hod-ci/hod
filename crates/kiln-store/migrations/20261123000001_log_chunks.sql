-- Phase 8: a running attempt's log waits here, chunk by chunk, so it
-- survives a server restart. When the attempt ends, its chunks become one
-- blob and are deleted (docs/design/server-state.md). Rows are only
-- inserted and deleted, so vacuum reuses their space; it runs early here,
-- because the table turns over all the time.
CREATE TABLE log_chunks (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    -- Where the chunk starts in the attempt's stored log.
    "offset"  bigint NOT NULL,
    data      bytea NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, "offset"),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
) WITH (
    autovacuum_vacuum_scale_factor = 0.01,
    toast.autovacuum_vacuum_scale_factor = 0.01
);

-- The attempt's log, as stored so far:
--   events_seq: the last runner event stored (PushJobEvents is idempotent
--     across server restarts);
--   log_received: bytes of the runner's log stream received, including any
--     dropped past the size limit: where the next chunk starts;
--   log_len: bytes stored (log_chunks, then the blob);
--   log_stored: the log is in blob storage and log_chunks has none of it.
ALTER TABLE job_attempts
    ADD COLUMN events_seq   bigint NOT NULL DEFAULT 0,
    ADD COLUMN log_received bigint NOT NULL DEFAULT 0,
    ADD COLUMN log_len      bigint NOT NULL DEFAULT 0,
    ADD COLUMN log_stored   boolean NOT NULL DEFAULT false;

-- Attempts that ended before this migration have their logs in blob
-- storage already, or lost them.
UPDATE job_attempts SET log_stored = true WHERE finished_at IS NOT NULL;

-- The archiver's sweep, across orgs: ended attempts whose logs are still
-- in log_chunks.
CREATE INDEX job_attempts_unarchived ON job_attempts (finished_at)
    WHERE finished_at IS NOT NULL AND NOT log_stored;
