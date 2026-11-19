-- Runners run jobs (walking-skeleton.md, phase 4; docs/design/server-state.md).

-- Where each step starts in its job's log: a job has one log, the setup log
-- then each step's, and a step's log is the range from its offset to the
-- next step's.
ALTER TABLE steps ADD COLUMN log_offset bigint;

-- A runner's jobs, for its Sync: leases to renew, replies that were lost.
CREATE INDEX jobs_by_runner ON jobs (org_id, runner_id) WHERE status IN ('assigned', 'running');
