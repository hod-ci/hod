SET LOCAL lock_timeout = '5s';

-- The server's time: now(), moved by kiln.now_offset when the setting is
-- there. Only a test clock sets it (kiln_store::clock, docs/design/testing.md
-- section 1), so tests can make leases, retries and schedules come due
-- without waiting. Every query and column default reads the time from here,
-- never from now() itself.
CREATE FUNCTION kiln_now() RETURNS timestamptz
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT now() + coalesce(nullif(current_setting('kiln.now_offset', true), '')::interval, interval '0') $$;

ALTER TABLE orgs ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE projects ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE server_keys ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE runs ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE runners ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE runners ALTER COLUMN last_seen_at SET DEFAULT kiln_now();
ALTER TABLE registration_tokens ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE job_attempts ALTER COLUMN assigned_at SET DEFAULT kiln_now();
ALTER TABLE job_tokens ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE kiln_pushes ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE cache_entries ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE cache_entries ALTER COLUMN last_used_at SET DEFAULT kiln_now();
ALTER TABLE webhook_deliveries ALTER COLUMN next_attempt_at SET DEFAULT kiln_now();
ALTER TABLE webhook_deliveries ALTER COLUMN received_at SET DEFAULT kiln_now();
ALTER TABLE commit_statuses ALTER COLUMN next_attempt_at SET DEFAULT kiln_now();
ALTER TABLE commit_statuses ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE commit_statuses ALTER COLUMN updated_at SET DEFAULT kiln_now();
ALTER TABLE schedules ALTER COLUMN created_at SET DEFAULT kiln_now();
ALTER TABLE schedules ALTER COLUMN updated_at SET DEFAULT kiln_now();
ALTER TABLE schedule_fires ALTER COLUMN next_attempt_at SET DEFAULT kiln_now();
ALTER TABLE schedule_fires ALTER COLUMN created_at SET DEFAULT kiln_now();
