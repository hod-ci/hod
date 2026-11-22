-- A sender's claim on a commit status while it posts it. Kept apart from
-- next_attempt_at, which a new version resets to now(): a row being posted
-- can't be claimed again, by another server, until that post has ended, so
-- an older version can never land after a newer one.
ALTER TABLE commit_statuses ADD COLUMN claimed_until timestamptz NOT NULL DEFAULT '-infinity';
