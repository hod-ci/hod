-- What a job attempt's gateway guard saw (`guards:`,
-- docs/design/components.md, section 10): each host it looked up or
-- connected to, by the step it happened during.
SET LOCAL lock_timeout = '5s';

CREATE TABLE job_guard_hosts (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    attempt   integer NOT NULL,
    -- The order the runner sent them in: by step, name, address, port.
    idx       integer NOT NULL,
    -- The guard's component, and its mode: audit or block.
    origin    text NOT NULL,
    mode      text NOT NULL,
    -- From 1; 0 outside every step.
    step      integer NOT NULL,
    name      text NOT NULL,
    address   text NOT NULL,
    port      integer NOT NULL,
    protocol  text NOT NULL,
    verdict   text NOT NULL CHECK (verdict IN ('allowed', 'blocked')),
    count     integer NOT NULL,
    PRIMARY KEY (org_id, job_id, attempt, idx),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt)
        ON DELETE CASCADE
);
