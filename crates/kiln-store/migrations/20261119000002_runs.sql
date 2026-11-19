-- Triggering and planning runs (walking-skeleton.md, phase 3;
-- docs/design/server-state.md).

-- Run numbers are taken from the project row: the UPDATE that takes one
-- locks the row, so two runs created at once get different numbers.
ALTER TABLE projects ADD COLUMN next_run_number bigint NOT NULL DEFAULT 1;
-- Projects are found by repository URL on trigger.
ALTER TABLE projects ADD CONSTRAINT projects_org_id_repo_url_key UNIQUE (org_id, repo_url);

-- Set once by CancelRun. The run's status is still derived from its jobs:
-- it becomes 'cancelled' when they have all ended.
ALTER TABLE runs ADD COLUMN cancelled_at timestamptz;
