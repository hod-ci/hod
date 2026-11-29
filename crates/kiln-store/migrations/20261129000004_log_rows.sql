-- Log rows (docs/design/logs.md): the log hub's terminal model turns each
-- log (an attempt's, or one of its services') into numbered rows as its
-- bytes are stored, in the same transaction. `log` is '' for the job's
-- log, else the service's name.
SET LOCAL lock_timeout = '5s';

-- A job that printed more than the server's log limit fails.
INSERT INTO reason_codes (code, result) VALUES ('log_limit', 'failure');

-- Each log's model: its saved state (kiln-log), and how far it has read.
CREATE TABLE log_models (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    log       text NOT NULL,
    -- The model version that built the rows: a log is never rebuilt by
    -- another.
    version   integer NOT NULL,
    -- Bytes of the stored log the model has read.
    fed       bigint NOT NULL,
    -- Final rows so far.
    rows      bigint NOT NULL,
    -- Escape sequences and controls the model didn't apply.
    ignored   bigint NOT NULL DEFAULT 0,
    -- The log ended: every row is final and every group closed.
    finished  boolean NOT NULL DEFAULT false,
    -- The model, saved (kiln_log::Model::save). Its live area is the
    -- running log's last rows, which may still change.
    state     bytea NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, log),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
) WITH (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.02
);

-- Final rows, a segment at a time: each a zstd-compressed run of JSON
-- lines (kiln_api::LogRow without `plain`). While the attempt runs, each
-- stored batch adds a segment in `data`; when its logs are archived, the
-- segments are merged and moved into one blob per log, and `data` gives
-- way to the segment's place in it.
CREATE TABLE log_segments (
    org_id       uuid NOT NULL,
    job_id       uuid NOT NULL,
    attempt      integer NOT NULL,
    log          text NOT NULL,
    first_n      bigint NOT NULL,
    count        integer NOT NULL,
    -- Unix milliseconds of its first and last rows.
    first_ts     bigint NOT NULL,
    last_ts      bigint NOT NULL,
    errors       integer NOT NULL DEFAULT 0,
    warnings     integer NOT NULL DEFAULT 0,
    data         bytea,
    blob_offset  bigint,
    blob_len     bigint,
    PRIMARY KEY (org_id, job_id, attempt, log, first_n),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE,
    CHECK ((data IS NULL) = (blob_offset IS NOT NULL))
) WITH (
    autovacuum_vacuum_scale_factor = 0.02,
    toast.autovacuum_vacuum_scale_factor = 0.02
);

-- A log's style table: rows refer to styles by index.
CREATE TABLE log_styles (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    log       text NOT NULL,
    idx       integer NOT NULL,
    style     jsonb NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, log, idx),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
);

-- The group tree: steps, the setup, and the program's `::group::`s.
CREATE TABLE log_groups (
    org_id     uuid NOT NULL,
    job_id     uuid NOT NULL,
    attempt    integer NOT NULL,
    log        text NOT NULL,
    id         integer NOT NULL,
    parent     integer,
    kind       text NOT NULL CHECK (kind IN ('setup', 'step', 'group')),
    step       integer,
    title      text NOT NULL DEFAULT '',
    first_n    bigint NOT NULL,
    -- Null while the group is open.
    last_n     bigint,
    collapsed  boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, job_id, attempt, log, id),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
);

-- Rows the program marked (`::error::`, `::warning::`, `::notice::`).
CREATE TABLE log_marks (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    log       text NOT NULL,
    n         bigint NOT NULL,
    level     text NOT NULL CHECK (level IN ('error', 'warning', 'notice')),
    PRIMARY KEY (org_id, job_id, attempt, log, n),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
);
