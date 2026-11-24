-- Concurrency groups (docs/design/pipeline-format.md, section 12). A run
-- (the pipeline's group) or a job (its own) is a member of a group, named
-- when the run is planned. Groups are shared across the org's projects.
-- A member joins (group_joined_at) when it is ready to go, and holds the
-- group from its admission (group_admitted_at) until it ends; admission
-- (kiln-server/src/groups.rs) is the only place that admits or supersedes.
ALTER TABLE runs
    ADD COLUMN concurrency_group text,
    ADD COLUMN concurrency_policy text
        CHECK (concurrency_policy IN ('buffer_all', 'buffer_one', 'skip', 'cancel_other')),
    ADD COLUMN group_joined_at timestamptz,
    ADD COLUMN group_admitted_at timestamptz,
    -- Why the run was cancelled: its jobs end with this code and reason,
    -- also those that were with a runner.
    ADD COLUMN cancel_code text NOT NULL DEFAULT 'cancelled'
        CHECK (cancel_code IN ('cancelled', 'superseded')),
    ADD COLUMN cancel_reason text NOT NULL DEFAULT 'the run was cancelled',
    ADD CONSTRAINT runs_policy_with_group
        CHECK ((concurrency_group IS NULL) = (concurrency_policy IS NULL));

ALTER TABLE jobs
    ADD COLUMN concurrency_group text,
    ADD COLUMN concurrency_policy text
        CHECK (concurrency_policy IN ('buffer_all', 'buffer_one', 'skip', 'cancel_other')),
    ADD COLUMN group_joined_at timestamptz,
    ADD COLUMN group_admitted_at timestamptz,
    -- Why a `canceling` job is being cancelled: it ends with these, not
    -- with what its runner reports.
    ADD COLUMN cancel_code text,
    ADD COLUMN cancel_reason text NOT NULL DEFAULT '',
    ADD CONSTRAINT jobs_policy_with_group
        CHECK ((concurrency_group IS NULL) = (concurrency_policy IS NULL));

-- waiting: the run is in a concurrency group that hasn't admitted it.
ALTER TABLE runs DROP CONSTRAINT runs_status_check;
ALTER TABLE runs ADD CONSTRAINT runs_status_check
    CHECK (status IN ('queued', 'waiting', 'running', 'canceling', 'ended'));

-- superseded: a newer member of the job's (or its run's) concurrency group
-- cancelled it.
ALTER TABLE jobs DROP CONSTRAINT jobs_reason_code_check;
ALTER TABLE jobs ADD CONSTRAINT jobs_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled',
    'superseded'));
ALTER TABLE job_attempts DROP CONSTRAINT job_attempts_reason_code_check;
ALTER TABLE job_attempts ADD CONSTRAINT job_attempts_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled',
    'superseded'));

-- Admission finds groups with members waiting to join, across orgs (like
-- the lease watcher's sweeps), and reads a group's members.
CREATE INDEX runs_group_waiting ON runs (concurrency_group)
    WHERE status = 'waiting';
CREATE INDEX jobs_group_waiting ON jobs (concurrency_group)
    WHERE status = 'waiting' AND group_joined_at IS NOT NULL AND group_admitted_at IS NULL;
CREATE INDEX runs_group_members ON runs (org_id, concurrency_group)
    WHERE concurrency_group IS NOT NULL AND status <> 'ended';
CREATE INDEX jobs_group_members ON jobs (org_id, concurrency_group)
    WHERE concurrency_group IS NOT NULL AND status <> 'ended';
