-- The job model (walking-skeleton.md, phase 4.5; docs/design/server-state.md,
-- section 3): a job's status says where it is, its result how it ended, and
-- its reason code why. Every attempt keeps a row of its own.

-- Runs: status queued, running, canceling, ended; result once ended; the
-- attempt counts reruns of the run's failed jobs.
ALTER TABLE runs DROP CONSTRAINT runs_status_check;
ALTER TABLE runs
    ADD COLUMN result text CHECK (result IN ('success', 'failure', 'cancelled')),
    ADD COLUMN attempt integer NOT NULL DEFAULT 1;
UPDATE runs SET
    result = CASE status
        WHEN 'succeeded' THEN 'success'
        WHEN 'failed' THEN 'failure'
        WHEN 'cancelled' THEN 'cancelled'
    END,
    status = CASE
        WHEN status IN ('succeeded', 'failed', 'cancelled') THEN 'ended'
        WHEN cancelled_at IS NOT NULL THEN 'canceling'
        ELSE status
    END;
ALTER TABLE runs
    ADD CONSTRAINT runs_status_check CHECK (status IN ('queued', 'running', 'canceling', 'ended')),
    ADD CONSTRAINT runs_result_when_ended CHECK ((status = 'ended') = (result IS NOT NULL));

-- Jobs: status pending, waiting (reserved), queued, assigned, running,
-- canceling, ended; result and reason code once ended.
ALTER TABLE jobs DROP CONSTRAINT jobs_status_check;
ALTER TABLE jobs
    ADD COLUMN result text CHECK (result IN (
        'success', 'failure', 'error', 'cancelled', 'skipped', 'timed_out')),
    ADD COLUMN reason_code text CHECK (reason_code IN (
        'script', 'missing_output', 'expression', 'setup', 'checkout', 'runner_error',
        'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled')),
    -- The run attempt the job's current result belongs to.
    ADD COLUMN run_attempt integer NOT NULL DEFAULT 1;

-- Old rows: the old status says the result; the code is the closest match
-- for the reason the old code wrote.
UPDATE jobs j SET
    result = CASE j.status
        WHEN 'succeeded' THEN 'success'
        WHEN 'failed' THEN CASE WHEN j.reason LIKE 'checkout failed%' THEN 'error' ELSE 'failure' END
        WHEN 'cancelled' THEN 'cancelled'
        WHEN 'skipped' THEN 'skipped'
        WHEN 'lost' THEN 'error'
    END,
    reason_code = CASE j.status
        WHEN 'failed' THEN CASE
            WHEN j.reason LIKE 'checkout failed%' THEN 'checkout'
            WHEN j.reason LIKE 'if: %' OR j.reason LIKE 'image: %' OR j.reason LIKE 'env.%'
                THEN 'expression'
            WHEN j.reason LIKE '%declares output%' THEN 'missing_output'
            ELSE 'script'
        END
        WHEN 'cancelled' THEN 'cancelled'
        WHEN 'skipped' THEN CASE WHEN j.reason LIKE 'needs %' THEN 'dependency' ELSE 'condition' END
        WHEN 'lost' THEN 'runner_lost'
    END,
    status = CASE
        WHEN j.status IN ('succeeded', 'failed', 'cancelled', 'skipped', 'lost') THEN 'ended'
        WHEN j.status IN ('assigned', 'running')
             AND EXISTS (SELECT 1 FROM runs r
                         WHERE r.org_id = j.org_id AND r.id = j.run_id
                           AND r.cancelled_at IS NOT NULL)
            THEN 'canceling'
        ELSE j.status
    END;

ALTER TABLE jobs
    ADD CONSTRAINT jobs_status_check CHECK (status IN (
        'pending', 'waiting', 'queued', 'assigned', 'running', 'canceling', 'ended')),
    ADD CONSTRAINT jobs_result_when_ended CHECK ((status = 'ended') = (result IS NOT NULL)),
    ADD CONSTRAINT jobs_code_unless_success CHECK (
        (result IS NULL OR result = 'success') = (reason_code IS NULL));

-- A canceling job is still leased: its runner is stopping it.
DROP INDEX jobs_leased;
CREATE INDEX jobs_leased ON jobs (lease_expires_at)
    WHERE status IN ('assigned', 'running', 'canceling');
DROP INDEX jobs_by_runner;
CREATE INDEX jobs_by_runner ON jobs (org_id, runner_id)
    WHERE status IN ('assigned', 'running', 'canceling');
-- The queue timeout finds jobs no runner took.
-- (jobs_queued, on (org_id, queued_at), serves dispatch; this one the sweep
-- across orgs.)
CREATE INDEX jobs_queued_since ON jobs (queued_at) WHERE status = 'queued';

-- Every assignment of a job. A row is written when the job is assigned and
-- closed when the attempt ends, then never changed again. `attempt` counts
-- every assignment over the job's life, across the run's attempts, so logs
-- and steps (keyed by it too) stay unique.
CREATE TABLE job_attempts (
    org_id       uuid NOT NULL,
    job_id       uuid NOT NULL,
    attempt      integer NOT NULL,
    run_attempt  integer NOT NULL,
    runner_id    uuid,
    lease_seq    bigint NOT NULL,
    assigned_at  timestamptz NOT NULL DEFAULT now(),
    -- Set by the first lease renewal: the runner has the job. An attempt
    -- that never started costs no retry.
    started_at   timestamptz,
    finished_at  timestamptz,
    result       text CHECK (result IN (
                     'success', 'failure', 'error', 'cancelled', 'skipped', 'timed_out')),
    reason_code  text CHECK (reason_code IN (
                     'script', 'missing_output', 'expression', 'setup', 'checkout',
                     'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency',
                     'cancelled')),
    reason       text NOT NULL DEFAULT '',
    PRIMARY KEY (org_id, job_id, attempt),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id),
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id)
);

-- Old jobs' latest attempts; earlier ones weren't recorded. A job back in
-- the queue has no attempt in progress, so it gets none.
INSERT INTO job_attempts (org_id, job_id, attempt, run_attempt, runner_id, lease_seq,
                          assigned_at, started_at, finished_at, result, reason_code, reason)
SELECT org_id, id, attempt, 1, runner_id, lease_seq,
       coalesce(started_at, queued_at, now()), started_at, finished_at,
       result, reason_code, CASE WHEN status = 'ended' THEN reason ELSE '' END
FROM jobs WHERE attempt > 0 AND status IN ('assigned', 'running', 'canceling', 'ended');

-- Runners not seen for a while are marked gone by the lease watcher.
CREATE INDEX runners_seen ON runners (last_seen_at) WHERE status <> 'gone';
