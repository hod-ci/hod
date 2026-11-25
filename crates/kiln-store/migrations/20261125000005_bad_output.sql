-- Typed step outputs (docs/design/pipeline-format.md, Outputs): a step that
-- writes an output of the wrong type, or too large, fails its job with
-- `bad_output`.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('bad_output', 'failure');
