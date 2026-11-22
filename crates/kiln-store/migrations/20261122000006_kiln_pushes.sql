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
