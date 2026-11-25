-- squawk-ignore-file
-- (The baseline creates every table, empty: nothing to lock out.)
--
-- The server's state (docs/design/server-state.md), as one baseline: the
-- migrations written before the first release, squashed. From the first
-- release on, migrations only go forward (CONTRIBUTING.md, Migrations).
--
-- Conventions:
-- - Every org-data table has org_id first in its primary key and indexes
--   (ADR-0011).
-- - IDs are UUIDv7, made by the server (the uuidv7() defaults are for
--   people writing rows by hand).
-- - Deleting a run deletes everything under it (ON DELETE CASCADE), so
--   retention deletes runs; every foreign key has an index for that.
-- - Statuses are text with CHECK constraints, so adding one is a plain
--   migration.
-- - Secrets are stored as SHA-256 hashes.

CREATE TABLE orgs (
    id          uuid PRIMARY KEY DEFAULT uuidv7(),
    name        text NOT NULL UNIQUE,
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE projects (
    org_id           uuid NOT NULL REFERENCES orgs (id),
    id               uuid NOT NULL DEFAULT uuidv7(),
    name             text NOT NULL,
    -- Projects are found by repository URL on trigger.
    repo_url         text NOT NULL,
    default_branch   text NOT NULL,
    -- Run numbers are taken from the project row: the UPDATE that takes one
    -- locks the row, so two runs created at once get different numbers.
    next_run_number  bigint NOT NULL DEFAULT 1,
    created_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, name),
    UNIQUE (org_id, repo_url)
);

-- Server-wide secrets, such as the key that signs blob URLs. Not org data.
CREATE TABLE server_keys (
    name        text PRIMARY KEY,
    secret      bytea NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now()
);

-- Runs ------------------------------------------------------------------

-- A run's status is derived from its jobs: queued, waiting (in a
-- concurrency group that hasn't admitted it), running, canceling, ended;
-- its result once ended. The attempt counts reruns of its failed jobs.
CREATE TABLE runs (
    org_id              uuid NOT NULL,
    id                  uuid NOT NULL DEFAULT uuidv7(),
    project_id          uuid NOT NULL,
    number              bigint NOT NULL,
    status              text NOT NULL
        CHECK (status IN ('queued', 'waiting', 'running', 'canceling', 'ended')),
    result              text CHECK (result IN ('success', 'failure', 'cancelled')),
    attempt             integer NOT NULL DEFAULT 1,
    trigger             text NOT NULL,
    sha                 text NOT NULL,
    ref                 text NOT NULL,
    event               bytea NOT NULL,  -- kiln.v1.Event
    pipeline_ir         bytea NOT NULL,  -- kiln.v1.Pipeline
    -- A run whose repository is on a configured forge reports commit
    -- statuses there: the forge kind and the repository's owner/name on it.
    forge               text,
    forge_repo          text,
    -- Concurrency groups (docs/design/pipeline-format.md, section 12): the
    -- pipeline's group, named when the run is planned and shared across the
    -- org's projects. A member joins (group_joined_at) when it is ready to
    -- go, and holds the group from its admission (group_admitted_at) until
    -- it ends; admission (kiln-server/src/groups.rs) is the only place that
    -- admits or supersedes.
    concurrency_group   text,
    concurrency_policy  text
        CHECK (concurrency_policy IN ('buffer_all', 'buffer_one', 'skip', 'cancel_other')),
    group_joined_at     timestamptz,
    group_admitted_at   timestamptz,
    -- Set once by CancelRun. The run's status is still derived from its
    -- jobs: it becomes 'ended' when they have all ended.
    cancelled_at        timestamptz,
    -- Why the run was cancelled: its jobs end with this code and reason,
    -- also those that were with a runner.
    cancel_code         text NOT NULL DEFAULT 'cancelled'
        CHECK (cancel_code IN ('cancelled', 'superseded')),
    cancel_reason       text NOT NULL DEFAULT 'the run was cancelled',
    created_at          timestamptz NOT NULL DEFAULT now(),
    started_at          timestamptz,
    finished_at         timestamptz,
    version             bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, project_id, number),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id),
    CONSTRAINT runs_result_when_ended CHECK ((status = 'ended') = (result IS NOT NULL)),
    CONSTRAINT runs_forge_repo CHECK ((forge IS NULL) = (forge_repo IS NULL)),
    CONSTRAINT runs_policy_with_group
        CHECK ((concurrency_group IS NULL) = (concurrency_policy IS NULL))
);

-- Admission finds groups with members waiting to join, across orgs (like
-- the lease watcher's sweeps), and reads a group's members.
CREATE INDEX runs_group_waiting ON runs (concurrency_group)
    WHERE status = 'waiting';
CREATE INDEX runs_group_members ON runs (org_id, concurrency_group)
    WHERE concurrency_group IS NOT NULL AND status <> 'ended';

-- Runners ---------------------------------------------------------------

-- Each runner registers an Ed25519 public key and gets 1 h access tokens
-- by signing assertions with it (ADR-0013).
CREATE TABLE runners (
    org_id        uuid NOT NULL REFERENCES orgs (id),
    id            uuid NOT NULL DEFAULT uuidv7(),
    pool          text NOT NULL,
    name          text NOT NULL,
    labels        text[] NOT NULL,
    capabilities  text[] NOT NULL,
    os            text NOT NULL,
    arch          text NOT NULL,
    version       text NOT NULL,
    slots         integer NOT NULL CHECK (slots > 0),
    ephemeral     boolean NOT NULL,
    status        text NOT NULL CHECK (status IN ('online', 'draining', 'gone')),
    public_key    bytea CHECK (octet_length(public_key) = 32),
    created_at    timestamptz NOT NULL DEFAULT now(),
    -- Moved forward by the runner's calls, at most every 30 s, so it costs
    -- little. Not indexed, so that write is a HOT update; the lease
    -- watcher's sweep for runners not seen for a while reads the table.
    last_seen_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id)
);
-- Assertions name a runner by its ID alone.
CREATE UNIQUE INDEX runners_by_id ON runners (id);

-- Registration tokens: the server's configured token (KILN_RUNNER_TOKEN)
-- is replaced on every start; tokens created through the API are kept.
CREATE TABLE registration_tokens (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    id          uuid NOT NULL DEFAULT uuidv7(),
    pool        text NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    one_time    boolean NOT NULL,
    source      text NOT NULL DEFAULT 'api' CHECK (source IN ('config', 'api')),
    expires_at  timestamptz,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id)
);
CREATE INDEX registration_tokens_by_org ON registration_tokens (org_id, created_at);

CREATE TABLE runner_access_tokens (
    org_id      uuid NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    runner_id   uuid NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id) ON DELETE CASCADE
);
CREATE INDEX runner_access_tokens_expiry ON runner_access_tokens (expires_at);
CREATE INDEX runner_access_tokens_by_runner ON runner_access_tokens (org_id, runner_id);

-- The jti of every assertion accepted, until it expires, so none is
-- accepted twice.
CREATE TABLE runner_assertions (
    org_id      uuid NOT NULL,
    runner_id   uuid NOT NULL,
    jti         text NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, runner_id, jti),
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id) ON DELETE CASCADE
);
CREATE INDEX runner_assertions_expiry ON runner_assertions (expires_at);

-- Jobs ------------------------------------------------------------------

-- Why a job or an attempt ended without success, and the result each code
-- gives (kiln_api::ReasonCode, whose list a test compares with this one).
-- A table, not a CHECK, so a new code is one INSERT in a migration.
CREATE TABLE reason_codes (
    code    text PRIMARY KEY,
    result  text NOT NULL CHECK (result IN (
                'failure', 'error', 'cancelled', 'skipped', 'timed_out'))
);
INSERT INTO reason_codes (code, result) VALUES
    ('script', 'failure'),
    ('missing_output', 'failure'),
    ('output_conflict', 'failure'),
    ('expression', 'failure'),
    ('setup', 'error'),
    ('storage', 'error'),
    ('checkout', 'error'),
    ('runner_error', 'error'),
    ('runner_lost', 'error'),
    ('no_runner', 'error'),
    ('condition', 'skipped'),
    ('dependency', 'skipped'),
    ('cancelled', 'cancelled'),
    ('superseded', 'cancelled'),
    ('timeout', 'timed_out');

-- A job's status says where it is (pending, waiting, queued, assigned,
-- running, canceling, ended), its result how it ended, and its reason code
-- why (docs/design/server-state.md, section 3).
CREATE TABLE jobs (
    org_id              uuid NOT NULL,
    id                  uuid NOT NULL DEFAULT uuidv7(),
    run_id              uuid NOT NULL,
    name                text NOT NULL,
    needs               text[] NOT NULL,
    runs_on             text[] NOT NULL,
    capabilities        text[] NOT NULL,
    -- Build matrices (docs/design/pipeline-format.md, Matrices): the job
    -- key a job is an instance of ('' for a plain job), its 1-based place
    -- in the matrix (0 for a plain job), and the matrix's fail_fast and
    -- max_parallel (0: no limit), copied from the pipeline when the run is
    -- planned so the scheduler reads them from rows.
    matrix_of           text NOT NULL DEFAULT '',
    matrix_index        integer NOT NULL DEFAULT 0,
    fail_fast           boolean NOT NULL DEFAULT false,
    max_parallel        integer NOT NULL DEFAULT 0,
    -- The job's own `timeout:` in milliseconds, copied from the pipeline
    -- when the run is planned; 0 for the server's default. The lease
    -- watcher stops jobs a runner lets run past it.
    timeout_ms          bigint NOT NULL DEFAULT 0,
    status              text NOT NULL CHECK (status IN (
                            'pending', 'waiting', 'queued', 'assigned', 'running',
                            'canceling', 'ended')),
    result              text CHECK (result IN (
                            'success', 'failure', 'error', 'cancelled', 'skipped', 'timed_out')),
    reason_code         text REFERENCES reason_codes (code),
    reason              text NOT NULL DEFAULT '',
    -- It failed, and its `allow_failure:` allows that: it reads as a
    -- success to the jobs that need it and to the run.
    allowed_failure     boolean NOT NULL DEFAULT false,
    -- Assignments over the job's whole life, across the run's attempts.
    attempt             integer NOT NULL DEFAULT 0,
    -- The run attempt the job's current result belongs to.
    run_attempt         integer NOT NULL DEFAULT 1,
    max_attempts        integer NOT NULL DEFAULT 3,
    retry_running       boolean NOT NULL DEFAULT true,
    -- The current lease, which increases with every assignment and fences
    -- a runner that lost the job. Who holds it, and until when, is in
    -- job_leases; who held each one is in job_attempts.
    lease_seq           bigint NOT NULL DEFAULT 0,
    -- The job's own concurrency group (see runs).
    concurrency_group   text,
    concurrency_policy  text
        CHECK (concurrency_policy IN ('buffer_all', 'buffer_one', 'skip', 'cancel_other')),
    group_joined_at     timestamptz,
    group_admitted_at   timestamptz,
    -- Why a `canceling` job is being cancelled: it ends with these, not
    -- with what its runner reports.
    cancel_code         text,
    cancel_reason       text NOT NULL DEFAULT '',
    queued_at           timestamptz,
    started_at          timestamptz,
    finished_at         timestamptz,
    version             bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, run_id, name),
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id) ON DELETE CASCADE,
    CONSTRAINT jobs_result_when_ended CHECK ((status = 'ended') = (result IS NOT NULL)),
    CONSTRAINT jobs_code_unless_success CHECK (
        (result IS NULL OR result = 'success') = (reason_code IS NULL)),
    CONSTRAINT jobs_policy_with_group
        CHECK ((concurrency_group IS NULL) = (concurrency_policy IS NULL))
) WITH (
    -- Updated a handful of times per attempt: room for HOT updates, and
    -- vacuum before dead rows pile up in the dispatch indexes.
    fillfactor = 85,
    autovacuum_vacuum_scale_factor = 0.02
);

-- Dispatch reads the oldest queued jobs; partial, so it stays small.
CREATE INDEX jobs_queued ON jobs (org_id, queued_at) WHERE status = 'queued';
-- The queue timeout finds jobs no runner took, across orgs.
CREATE INDEX jobs_queued_since ON jobs (queued_at) WHERE status = 'queued';
-- Concurrency-group admission (see runs).
CREATE INDEX jobs_group_waiting ON jobs (concurrency_group)
    WHERE status = 'waiting' AND group_joined_at IS NOT NULL AND group_admitted_at IS NULL;
CREATE INDEX jobs_group_members ON jobs (org_id, concurrency_group)
    WHERE concurrency_group IS NOT NULL AND status <> 'ended';

-- The lease of each assigned, running or canceling job: a row from its
-- assignment until the lease ends. Kept apart from jobs because runners
-- renew leases all the time: this row is small, expires_at has no index
-- (the lease watcher reads the whole table, which holds only the jobs with
-- runners), and its page has room, so a renewal is a HOT update that
-- writes no index.
CREATE TABLE job_leases (
    org_id      uuid NOT NULL,
    job_id      uuid NOT NULL,
    runner_id   uuid NOT NULL,
    -- The jobs row's lease_seq when it was assigned.
    lease_seq   bigint NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, job_id),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE,
    -- A runner can't be deleted while it holds a lease.
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id)
) WITH (
    fillfactor = 50,
    autovacuum_vacuum_scale_factor = 0,
    autovacuum_vacuum_threshold = 1000
);
-- A runner's jobs, for its Sync: leases to renew, replies that were lost.
CREATE INDEX job_leases_by_runner ON job_leases (org_id, runner_id);

-- Every assignment of a job. A row is written when the job is assigned and
-- closed when the attempt ends, then never changed again but for its log's
-- state. `attempt` counts every assignment over the job's life, across the
-- run's attempts, so logs and steps (keyed by it too) stay unique.
CREATE TABLE job_attempts (
    org_id        uuid NOT NULL,
    job_id        uuid NOT NULL,
    attempt       integer NOT NULL,
    run_attempt   integer NOT NULL,
    runner_id     uuid,
    lease_seq     bigint NOT NULL,
    assigned_at   timestamptz NOT NULL DEFAULT now(),
    -- Set by the first lease renewal: the runner has the job. An attempt
    -- that never started costs no retry.
    started_at    timestamptz,
    finished_at   timestamptz,
    result        text CHECK (result IN (
                      'success', 'failure', 'error', 'cancelled', 'skipped', 'timed_out')),
    reason_code   text REFERENCES reason_codes (code),
    reason        text NOT NULL DEFAULT '',
    -- The exit code of the step that failed the attempt, if one did.
    exit_code     integer,
    -- The `retry:` rule (0-based) that ran the job again after this
    -- attempt; null if none did.
    retry_rule    smallint,
    -- The attempt's log, as stored so far:
    --   events_seq: the last runner event stored (PushJobEvents is
    --     idempotent across server restarts);
    --   log_received: bytes of the runner's log stream received, including
    --     any dropped past the size limit: where the next chunk starts;
    --   log_len: bytes stored (log_chunks, then the blob);
    --   log_stored: the log is in blob storage and log_chunks has none of it.
    events_seq    bigint NOT NULL DEFAULT 0,
    log_received  bigint NOT NULL DEFAULT 0,
    log_len       bigint NOT NULL DEFAULT 0,
    log_stored    boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, job_id, attempt),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id) ON DELETE SET NULL (runner_id)
) WITH (
    fillfactor = 85,
    autovacuum_vacuum_scale_factor = 0.02
);
CREATE INDEX job_attempts_by_runner ON job_attempts (org_id, runner_id)
    WHERE runner_id IS NOT NULL;
-- The archiver's sweep, across orgs: ended attempts whose logs are still
-- in log_chunks.
CREATE INDEX job_attempts_unarchived ON job_attempts (finished_at)
    WHERE finished_at IS NOT NULL AND NOT log_stored;

CREATE TABLE steps (
    org_id       uuid NOT NULL,
    job_id       uuid NOT NULL,
    attempt      integer NOT NULL,
    idx          integer NOT NULL,
    name         text NOT NULL,
    outcome      text CHECK (outcome IN (
                     'success', 'failure', 'skipped', 'cached', 'cancelled', 'timed_out')),
    exit_code    integer,
    reason       text NOT NULL DEFAULT '',
    -- Its failure was allowed (`allow_failure:`): the job went on.
    allowed      boolean NOT NULL DEFAULT false,
    started_at   timestamptz,
    duration_ms  bigint,
    -- Where the step starts in its job's log: a job has one log, the setup
    -- log then each step's, and a step's log is the range from its offset
    -- to the next step's.
    log_offset   bigint,
    PRIMARY KEY (org_id, job_id, attempt, idx),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
) WITH (autovacuum_vacuum_scale_factor = 0.05);

-- A running attempt's log waits here, chunk by chunk, so it survives a
-- server restart. When the attempt ends, its chunks become one blob and
-- are deleted. Rows are only inserted and deleted, so vacuum reuses their
-- space; it runs early here, because the table turns over all the time.
CREATE TABLE log_chunks (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    -- Where the chunk starts in the attempt's stored log.
    "offset"  bigint NOT NULL,
    data      bytea NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, "offset"),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
) WITH (
    autovacuum_vacuum_scale_factor = 0.01,
    toast.autovacuum_vacuum_scale_factor = 0.01
);

CREATE TABLE job_outputs (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    blob_key  text NOT NULL,
    size      bigint NOT NULL,
    sha256    text NOT NULL,
    PRIMARY KEY (org_id, job_id, blob_key),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE
);

-- Job tokens (ADR-0013): issued with each assignment, valid only while
-- that job holds that lease. Push tokens (ADR-0014) are job tokens of one
-- step, limited to the refs the step was granted.
CREATE TABLE job_tokens (
    org_id      uuid NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    job_id      uuid NOT NULL,
    lease_seq   bigint NOT NULL,
    kind        text NOT NULL CHECK (kind IN ('job', 'push')),
    -- For push tokens: the step's index and the ref patterns it may update.
    step_idx    integer,
    push_refs   text[] NOT NULL DEFAULT '{}',
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE
);
CREATE INDEX job_tokens_by_job ON job_tokens (org_id, job_id);

-- Pushes made by Kiln jobs through the git proxy (ADR-0014): their webhook
-- events start no runs, so a pipeline that pushes doesn't start itself
-- again. Kept for a day.
CREATE TABLE kiln_pushes (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    repo_url    text NOT NULL,
    git_ref     text NOT NULL,
    sha         text NOT NULL,
    job_id      uuid NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, repo_url, git_ref, sha)
);
CREATE INDEX kiln_pushes_age ON kiln_pushes (created_at);

-- Caches ----------------------------------------------------------------

-- The step and dependency caches (runner-protocol.md, section 8).
CREATE TABLE cache_entries (
    org_id        uuid NOT NULL,
    project_id    uuid NOT NULL,
    -- The ref scope it was written to, such as refs/heads/main or refs/pull/7.
    scope         text NOT NULL,
    -- Hex SHA-256: the step's cache key, or the dependency cache's exact key.
    key           text NOT NULL,
    kind          text NOT NULL CHECK (kind IN ('step', 'dependency')),
    -- What a dependency cache falls back on (hex SHA-256); '' for steps.
    family        text NOT NULL DEFAULT '',
    blob_key      text NOT NULL UNIQUE,
    size          bigint NOT NULL CHECK (size >= 0),
    sha256        text NOT NULL,
    -- The job that wrote it. No foreign key: entries can outlive their runs.
    job_id        uuid NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, project_id, scope, key),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id),
    CHECK ((kind = 'step') = (family = ''))
);
-- Least recently used first, per scope, for the size cap.
CREATE INDEX cache_entries_lru ON cache_entries (org_id, project_id, scope, last_used_at);
-- The newest entry of a family, for dependency-cache fallbacks.
CREATE INDEX cache_entries_family ON cache_entries (org_id, project_id, family, created_at)
    WHERE kind = 'dependency';
-- Entries unused for too long, for expiry.
CREATE INDEX cache_entries_unused ON cache_entries (last_used_at);

-- Forges (docs/design/forges.md) ----------------------------------------

-- Every webhook delivery, stored before it is answered (the forge doesn't
-- wait long or retry) and processed in the background. pending → done
-- (a run started), ignored (nothing to do) or failed.
CREATE TABLE webhook_deliveries (
    org_id           uuid NOT NULL REFERENCES orgs (id),
    id               uuid NOT NULL DEFAULT uuidv7(),
    forge            text NOT NULL,
    -- The forge's ID for the delivery; a redelivery repeats it.
    delivery_id      text NOT NULL,
    event            text NOT NULL,
    -- What the payload is about, for people; empty when it isn't parsed.
    ref              text NOT NULL DEFAULT '',
    sha              text NOT NULL DEFAULT '',
    body             bytea NOT NULL,
    status           text NOT NULL CHECK (status IN ('pending', 'done', 'ignored', 'failed')),
    reason           text NOT NULL DEFAULT '',
    run_id           uuid,
    -- Processing attempts; a fetch that fails is retried with backoff.
    attempts         integer NOT NULL DEFAULT 0,
    next_attempt_at  timestamptz NOT NULL DEFAULT now(),
    received_at      timestamptz NOT NULL DEFAULT now(),
    finished_at      timestamptz,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, forge, delivery_id),
    -- A delivery that started a run goes with it.
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id) ON DELETE CASCADE,
    CHECK ((status = 'done') = (run_id IS NOT NULL))
);
CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (received_at)
    WHERE status = 'pending';
CREATE INDEX webhook_deliveries_by_org ON webhook_deliveries (org_id, received_at DESC);
CREATE INDEX webhook_deliveries_by_run ON webhook_deliveries (org_id, run_id)
    WHERE run_id IS NOT NULL;

-- What Kiln wants the forge to show, one row per run and context
-- (`kiln/<job> (<trigger>)`, or `kiln (<trigger>)`, or `kiln` when the
-- pipeline couldn't start): a commit status, or a GitHub check run
-- (ADR-0015). Every change bumps `version`; the sender posts the newest
-- version and records it in `sent_version`, so bursts of changes collapse
-- into one post.
CREATE TABLE commit_statuses (
    org_id            uuid NOT NULL REFERENCES orgs (id),
    id                uuid NOT NULL DEFAULT uuidv7(),
    -- The run, or NULL for a pipeline that never became a run.
    run_id            uuid,
    -- Rows without a run are keyed by the delivery they came from.
    delivery_id       uuid,
    context           text NOT NULL,
    -- The job a run's row is about; empty for the run's own and a
    -- delivery's.
    job               text NOT NULL DEFAULT '',
    -- The job's run attempt; a new one makes the forge post a new report.
    attempt           integer NOT NULL DEFAULT 1,
    forge             text NOT NULL,
    forge_repo        text NOT NULL,
    sha               text NOT NULL,
    state             text NOT NULL CHECK (state IN (
                          'pending', 'success', 'failure', 'error', 'skipped', 'cancelled',
                          'timed_out')),
    description       text NOT NULL,
    target_url        text NOT NULL,
    started_at        timestamptz,
    completed_at      timestamptz,
    -- The forge's ID for what was posted (a check run's), and the attempt
    -- it was posted for. Empty for commit statuses, which have none.
    external_id       text NOT NULL DEFAULT '',
    external_attempt  integer NOT NULL DEFAULT 0,
    version           bigint NOT NULL DEFAULT 1,
    sent_version      bigint NOT NULL DEFAULT 0,
    attempts          integer NOT NULL DEFAULT 0,
    next_attempt_at   timestamptz NOT NULL DEFAULT now(),
    -- A sender's claim on the row while it posts it. Kept apart from
    -- next_attempt_at, which a new version resets to now(): a row being
    -- posted can't be claimed again, by another server, until that post has
    -- ended, so an older version can never land after a newer one.
    claimed_until     timestamptz NOT NULL DEFAULT '-infinity',
    last_error        text NOT NULL DEFAULT '',
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, delivery_id) REFERENCES webhook_deliveries (org_id, id)
        ON DELETE CASCADE,
    CHECK ((run_id IS NULL) <> (delivery_id IS NULL))
);
CREATE UNIQUE INDEX commit_statuses_run ON commit_statuses (org_id, run_id, context)
    WHERE run_id IS NOT NULL;
CREATE UNIQUE INDEX commit_statuses_delivery ON commit_statuses (org_id, delivery_id, context)
    WHERE delivery_id IS NOT NULL;
CREATE INDEX commit_statuses_unsent ON commit_statuses (next_attempt_at)
    WHERE version > sent_version;
