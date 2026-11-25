-- Typed step outputs (docs/design/pipeline-format.md, Outputs): the values a
-- succeeded job's steps wrote, as JSON ("1.2.0", true, 42, ["a"]), for the
-- jobs that need it. At most 64 KiB per job, checked by the runner and the
-- server.
SET LOCAL lock_timeout = '5s';

CREATE TABLE job_output_values (
    org_id  uuid NOT NULL,
    job_id  uuid NOT NULL,
    name    text NOT NULL,
    value   jsonb NOT NULL,
    PRIMARY KEY (org_id, job_id, name),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE
);
