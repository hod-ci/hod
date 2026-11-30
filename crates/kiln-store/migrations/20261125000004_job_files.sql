-- A step's `outputs:` (file paths) became `files:`, and `outputs:` now
-- declares typed values (design/pipeline-format.md, Outputs), so the
-- file archives' table takes the new name. Before the first release a
-- server may need a fresh database anyway (docs/content/self-hosting/upgrading.md).
SET LOCAL lock_timeout = '5s';

-- squawk-ignore renaming-table
ALTER TABLE job_outputs RENAME TO job_files;
-- squawk-ignore renaming-object
ALTER TABLE job_files RENAME CONSTRAINT job_outputs_pkey TO job_files_pkey;
-- squawk-ignore renaming-object
ALTER TABLE job_files RENAME CONSTRAINT job_outputs_org_id_job_id_fkey TO job_files_org_id_job_id_fkey;
