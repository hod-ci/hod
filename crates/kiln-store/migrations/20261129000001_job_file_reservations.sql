-- The job files an attempt may upload, reserved when PrepareUpload signs
-- the URL (bug sweep 2026-11-29, #10): KILN_JOB_FILES_LIMIT counts these,
-- so URLs signed but not yet used count too. Keyed by content, because a
-- runner prepares again for each try of the same upload, which reuses the
-- blob key files/<job>/<attempt>/<sha256>.tar.gz.
SET LOCAL lock_timeout = '5s';

CREATE TABLE job_file_reservations (
    org_id   uuid NOT NULL,
    job_id   uuid NOT NULL,
    attempt  int NOT NULL,
    sha256   text NOT NULL,
    size     bigint NOT NULL CHECK (size >= 0),
    PRIMARY KEY (org_id, job_id, attempt, sha256),
    FOREIGN KEY (org_id, job_id, attempt) REFERENCES job_attempts (org_id, job_id, attempt) ON DELETE CASCADE
);
