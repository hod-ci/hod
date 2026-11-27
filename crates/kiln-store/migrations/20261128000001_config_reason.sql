-- A job that asks for something that can't work on any runner (an image
-- that doesn't exist or may not be pulled, docker: true or services on a
-- host job) fails with `config`, apart from `setup`, the runner's fault.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('config', 'failure');
