-- GitHub check runs (ADR-0015): the outbox remembers what it posted, so a
-- later post updates it, and each job attempt gets a check run of its own.
ALTER TABLE commit_statuses
    -- The job's run attempt; a new one makes the forge post a new report.
    -- The job a run's row is about; empty for a delivery's.
    ADD COLUMN job              text NOT NULL DEFAULT '',
    ADD COLUMN attempt          integer NOT NULL DEFAULT 1,
    ADD COLUMN started_at       timestamptz,
    ADD COLUMN completed_at     timestamptz,
    -- The forge's ID for what was posted (a check run's), and the attempt it
    -- was posted for. Empty for commit statuses, which have none.
    ADD COLUMN external_id      text NOT NULL DEFAULT '',
    ADD COLUMN external_attempt integer NOT NULL DEFAULT 0;

ALTER TABLE commit_statuses DROP CONSTRAINT commit_statuses_state_check;
ALTER TABLE commit_statuses ADD CONSTRAINT commit_statuses_state_check
    CHECK (state IN ('pending', 'success', 'failure', 'error', 'skipped', 'cancelled', 'timed_out'));
