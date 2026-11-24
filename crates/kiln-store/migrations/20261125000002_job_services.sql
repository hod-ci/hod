-- Service containers (`services:`, docs/design/execution.md): each job
-- attempt's services, and their logs while the attempt runs.
SET LOCAL lock_timeout = '5s';

-- A job attempt's services. A row appears with the service's first output
-- or event; `idx` keeps them in the order they appeared.
CREATE TABLE job_services (
    org_id        uuid NOT NULL,
    job_id        uuid NOT NULL,
    attempt       integer NOT NULL,
    name          text NOT NULL,
    idx           smallint NOT NULL,
    image         text NOT NULL DEFAULT '',
    -- starting: it wrote output but isn't ready (yet); ready: the steps
    -- ran with it; exited: it stopped while the job ran.
    status        text NOT NULL DEFAULT 'starting'
                  CHECK (status IN ('starting', 'ready', 'exited')),
    exit_code     integer,
    ready_at      timestamptz,
    exited_at     timestamptz,
    -- Its log, like job_attempts': bytes of the runner's stream received,
    -- and bytes stored (service_log_chunks, then a blob once the attempt's
    -- logs are archived: job_attempts.log_stored).
    log_received  bigint NOT NULL DEFAULT 0,
    log_len       bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (org_id, job_id, attempt, name),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
);

-- A running attempt's service logs wait here, like log_chunks.
CREATE TABLE service_log_chunks (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    service   text NOT NULL,
    -- Where the chunk starts in the service's stored log.
    "offset"  bigint NOT NULL,
    data      bytea NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, service, "offset"),
    FOREIGN KEY (org_id, job_id, attempt, service)
        REFERENCES job_services (org_id, job_id, attempt, name) ON DELETE CASCADE
) WITH (
    autovacuum_vacuum_scale_factor = 0.01,
    toast.autovacuum_vacuum_scale_factor = 0.01
);
