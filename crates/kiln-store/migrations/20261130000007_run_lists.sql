-- Run lists (design/ui.md, section 5): what a run is called and who started
-- it, kept as columns so lists can show and search them without decoding
-- the event. Their indexes follow, one per file, built concurrently.
SET LOCAL lock_timeout = '5s';

ALTER TABLE runs
  ADD COLUMN title text NOT NULL DEFAULT '',
  ADD COLUMN actor text NOT NULL DEFAULT '';

COMMENT ON COLUMN runs.title IS 'The pull request''s title, else the commit''s subject; empty if neither was known';
COMMENT ON COLUMN runs.actor IS 'Who started the run: the forge login, or the Kiln user''s name for a manual run';

-- Substring search over titles for run filters and ⌘K. pg_trgm is a trusted
-- extension (Postgres 13 and later), so the database's owner may create it.
CREATE EXTENSION IF NOT EXISTS pg_trgm;
