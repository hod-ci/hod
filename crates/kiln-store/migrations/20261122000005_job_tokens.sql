-- Job tokens (ADR-0013, phase 7): issued with each assignment, valid only
-- while that job holds that lease. Push tokens (ADR-0014) are job tokens
-- of one step, limited to the refs the step was granted.
CREATE TABLE job_tokens (
    org_id      uuid NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    job_id      uuid NOT NULL,
    lease_seq   bigint NOT NULL,
    kind        text NOT NULL CHECK (kind IN ('job', 'push')),
    -- For push tokens: the step's index and the ref patterns it may update.
    step_idx    integer,
    push_refs   text[] NOT NULL DEFAULT '{}',
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id)
);
CREATE INDEX job_tokens_by_job ON job_tokens (org_id, job_id);
