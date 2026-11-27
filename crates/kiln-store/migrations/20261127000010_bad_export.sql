-- Step components (docs/design/components.md, section 4): a component that
-- exports a variable its component.yaml doesn't declare, or a value that
-- holds a secret, fails its job with `bad_export`.
SET LOCAL lock_timeout = '5s';

INSERT INTO reason_codes (code, result) VALUES ('bad_export', 'failure');
