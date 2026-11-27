-- The audit trail of OIDC tokens (docs/design/secrets.md, phase S6): one
-- row per token signed for a step, refreshes included. It goes with the
-- job's run, as secret_releases do.
SET LOCAL lock_timeout = '5s';

CREATE TABLE identity_releases (
    org_id      uuid NOT NULL,
    id          uuid NOT NULL DEFAULT uuidv7(),
    job_id      uuid NOT NULL,
    attempt     integer NOT NULL,
    -- The step it was signed for, by index in the job.
    step        integer NOT NULL CHECK (step >= 0),
    -- The grant's name in the step's identity:, and its audience.
    name        text NOT NULL,
    audience    text NOT NULL,
    -- The token's jti and the key that signed it.
    jti         uuid NOT NULL,
    kid         text NOT NULL,
    issued_at   timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE
);
CREATE INDEX identity_releases_by_job ON identity_releases (org_id, job_id);
