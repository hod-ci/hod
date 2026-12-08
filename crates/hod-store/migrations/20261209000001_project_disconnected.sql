-- Not connected projects (design/connect-repository.md, sections 6 and 7).
-- A project whose repository the GitHub App can no longer see (removed from
-- the App's repositories, or the App uninstalled or suspended) is marked
-- with when and why, and keeps its runs, secrets, schedules and caches. Any
-- event or lookup through the App clears both again. Information, not a
-- lock: nothing refuses a Not connected project's runs.
SET LOCAL lock_timeout = '5s';

ALTER TABLE projects
    ADD COLUMN disconnected_at timestamptz,
    ADD COLUMN disconnected_reason text;
