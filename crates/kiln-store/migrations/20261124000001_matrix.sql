-- Build matrices (docs/design/pipeline-format.md, Matrices): the job key a
-- job is an instance of ('' for a plain job), its 1-based place in the
-- matrix (0 for a plain job), and the matrix's fail_fast and max_parallel
-- (0: no limit), copied from the pipeline when the run is planned so the
-- scheduler reads them from rows.
ALTER TABLE jobs
    ADD COLUMN matrix_of text NOT NULL DEFAULT '',
    ADD COLUMN matrix_index integer NOT NULL DEFAULT 0,
    ADD COLUMN fail_fast boolean NOT NULL DEFAULT false,
    ADD COLUMN max_parallel integer NOT NULL DEFAULT 0;

-- output_conflict: two needed jobs output one path with different contents.
ALTER TABLE jobs DROP CONSTRAINT jobs_reason_code_check;
ALTER TABLE jobs ADD CONSTRAINT jobs_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled'));
ALTER TABLE job_attempts DROP CONSTRAINT job_attempts_reason_code_check;
ALTER TABLE job_attempts ADD CONSTRAINT job_attempts_reason_code_check CHECK (reason_code IN (
    'script', 'missing_output', 'output_conflict', 'expression', 'setup', 'checkout',
    'runner_error', 'runner_lost', 'no_runner', 'condition', 'dependency', 'cancelled'));
