-- Runner trust (KIL-198, ADR-0003). A registration token, and every runner
-- registered with it, is protected or unprotected. Jobs of protected runs
-- (the default branch and tags) go only to protected runners, all others
-- only to unprotected ones: a pull request's job that takes over its
-- runner, through a privileged Docker daemon say, finds no release job's
-- secrets or job tokens there. Tokens and runners from before were all one
-- pool, which ran default-branch jobs: protected. One that took pull
-- requests on a machine of its own must register again with an
-- unprotected token (docs/content/self-hosting/upgrading.md).
SET LOCAL lock_timeout = '5s';
-- The defaults only fill in the rows from before. Every writer must say
-- which trust it means: a server from before this migration, inserting a
-- pull request's job, fails rather than queueing it for protected runners.
ALTER TABLE registration_tokens
    ADD COLUMN trust text NOT NULL DEFAULT 'protected'
        CHECK (trust IN ('protected', 'unprotected'));
-- squawk-ignore ban-drop-default
ALTER TABLE registration_tokens ALTER COLUMN trust DROP DEFAULT;
ALTER TABLE runners
    ADD COLUMN trust text NOT NULL DEFAULT 'protected'
        CHECK (trust IN ('protected', 'unprotected'));
-- squawk-ignore ban-drop-default
ALTER TABLE runners ALTER COLUMN trust DROP DEFAULT;
-- Set when the run is planned, from its event (hod_pipeline::event::
-- is_protected). Jobs from before, which reruns reuse, get it from their
-- run: not a pull request, and on the default branch or a tag.
ALTER TABLE jobs ADD COLUMN protected boolean NOT NULL DEFAULT false;
UPDATE jobs j SET protected = true
FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
WHERE r.org_id = j.org_id AND r.id = j.run_id
  AND r.trigger <> 'pull_request'
  AND (r.ref = 'refs/heads/' || p.default_branch OR starts_with(r.ref, 'refs/tags/'));
-- squawk-ignore ban-drop-default
ALTER TABLE jobs ALTER COLUMN protected DROP DEFAULT;
