-- A step that failed after the kernel's OOM killer killed one of the job's
-- processes fails the job with `oom`: a failure, which `retry: when: oom`
-- can match.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('oom', 'failure');
