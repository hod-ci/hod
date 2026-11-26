-- Secrets stored on the server (docs/design/secrets.md, section 4;
-- ADR-0018). The server encrypts each value before it gets here: these
-- tables only ever hold ciphertext, and the key isn't in the database.
SET LOCAL lock_timeout = '5s';

-- One row per secret, holding its current value only: a new value replaces
-- the old ciphertext and counts the version up.
CREATE TABLE secrets (
    -- Its own reference: an org-wide secret's project key is NULL, so the
    -- projects foreign key doesn't tie it to the org.
    org_id       uuid NOT NULL REFERENCES orgs (id),
    id           uuid NOT NULL DEFAULT uuidv7(),
    -- NULL: an org-wide secret, for every project of the org.
    project_id   uuid,
    name         text NOT NULL,
    -- A CEL rule over the run's event that must hold for the secret to be
    -- released; empty for none.
    rule         text NOT NULL DEFAULT '',
    -- Counts up with every value; part of the ciphertext's associated data.
    version      integer NOT NULL CHECK (version >= 1),
    -- How the value is sealed: 1 is a random data key per value, AES-256-GCM,
    -- the data key wrapped with AES-256-GCM by the key-encryption key.
    format       smallint NOT NULL CHECK (format = 1),
    -- Which key-encryption key wrapped the data key (a hash of it, not it).
    kek_id       text NOT NULL,
    wrapped_key  bytea NOT NULL,
    ciphertext   bytea NOT NULL,
    created_by   text NOT NULL,
    updated_by   text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT kiln_now(),
    updated_at   timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, project_id, name),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id) ON DELETE CASCADE
);
-- Rotation looks for data keys still wrapped by an old key.
CREATE INDEX secrets_by_kek ON secrets (kek_id);

-- The audit trail: one row per secret per job it was released to. It names
-- the secret rather than referencing it, so it outlives the secret; it goes
-- with the job's run.
CREATE TABLE secret_releases (
    org_id       uuid NOT NULL,
    id           uuid NOT NULL DEFAULT uuidv7(),
    job_id       uuid NOT NULL,
    -- The step it was released to, by index in the job.
    step         integer NOT NULL CHECK (step >= 0),
    -- Where the secret was found: NULL for the org's.
    project_id   uuid,
    secret_name  text NOT NULL,
    version      integer NOT NULL,
    released_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id) ON DELETE CASCADE
);
CREATE INDEX secret_releases_by_job ON secret_releases (org_id, job_id);
CREATE INDEX secret_releases_by_secret ON secret_releases (org_id, secret_name, released_at);
