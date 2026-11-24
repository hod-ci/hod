-- Failure handling (docs/design/pipeline-format.md, section 13): timeouts,
-- retries and allowed failures.

-- timeout: the job, or one of its steps, ran out of time (`timed_out`).
ALTER TABLE jobs DROP CONSTRAINT jobs_reason_code_check;
ALTER TABLE jobs ADD CONSTRAINT jobs_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled',
    'superseded', 'timeout'));
ALTER TABLE job_attempts DROP CONSTRAINT job_attempts_reason_code_check;
ALTER TABLE job_attempts ADD CONSTRAINT job_attempts_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled',
    'superseded', 'timeout'));

ALTER TABLE jobs
    -- The job's own `timeout:` in milliseconds, copied from the pipeline
    -- when the run is planned; 0 for the server's default. The lease
    -- watcher stops jobs a runner lets run past it.
    ADD COLUMN timeout_ms bigint NOT NULL DEFAULT 0,
    -- It failed, and its `allow_failure:` allows that: it reads as a
    -- success to the jobs that need it and to the run.
    ADD COLUMN allowed_failure boolean NOT NULL DEFAULT false;

ALTER TABLE job_attempts
    -- The exit code of the step that failed the attempt, if one did.
    ADD COLUMN exit_code integer,
    -- The `retry:` rule (0-based) that ran the job again after this
    -- attempt; null if none did.
    ADD COLUMN retry_rule smallint;

ALTER TABLE steps
    -- Its failure was allowed (`allow_failure:`): the job went on.
    ADD COLUMN allowed boolean NOT NULL DEFAULT false;
ALTER TABLE steps DROP CONSTRAINT steps_outcome_check;
ALTER TABLE steps ADD CONSTRAINT steps_outcome_check
    CHECK (outcome IN ('success', 'failure', 'skipped', 'cached', 'cancelled', 'timed_out'));
