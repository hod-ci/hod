-- The server's state (docs/design/server-state.md). Every org-data table has
-- org_id first in its primary key and indexes (ADR-0011). IDs are UUIDv7 made
-- by the server. Statuses are text with CHECK constraints, so adding one is a
-- plain migration.

CREATE TABLE orgs (
    id          uuid PRIMARY KEY,
    name        text NOT NULL UNIQUE,
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE projects (
    org_id          uuid NOT NULL REFERENCES orgs (id),
    id              uuid NOT NULL,
    name            text NOT NULL,
    repo_url        text NOT NULL,
    default_branch  text NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, name)
);

CREATE TABLE runs (
    org_id       uuid NOT NULL,
    id           uuid NOT NULL,
    project_id   uuid NOT NULL,
    number       bigint NOT NULL,
    status       text NOT NULL CHECK (status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')),
    trigger      text NOT NULL,
    sha          text NOT NULL,
    ref          text NOT NULL,
    event        bytea NOT NULL,  -- kiln.v1.Event
    pipeline_ir  bytea NOT NULL,  -- kiln.v1.Pipeline
    created_at   timestamptz NOT NULL DEFAULT now(),
    started_at   timestamptz,
    finished_at  timestamptz,
    version      bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, project_id, number),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id)
);

CREATE TABLE runners (
    org_id                 uuid NOT NULL REFERENCES orgs (id),
    id                     uuid NOT NULL,
    pool                   text NOT NULL,
    name                   text NOT NULL,
    labels                 text[] NOT NULL,
    capabilities           text[] NOT NULL,
    os                     text NOT NULL,
    arch                   text NOT NULL,
    version                text NOT NULL,
    slots                  integer NOT NULL CHECK (slots > 0),
    ephemeral              boolean NOT NULL,
    status                 text NOT NULL CHECK (status IN ('online', 'draining', 'gone')),
    credential_hash        bytea NOT NULL UNIQUE,  -- SHA-256
    credential_expires_at  timestamptz NOT NULL,
    created_at             timestamptz NOT NULL DEFAULT now(),
    last_seen_at           timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id)
);

CREATE TABLE jobs (
    org_id            uuid NOT NULL,
    id                uuid NOT NULL,
    run_id            uuid NOT NULL,
    name              text NOT NULL,
    needs             text[] NOT NULL,
    runs_on           text[] NOT NULL,
    capabilities      text[] NOT NULL,
    status            text NOT NULL CHECK (status IN (
                          'pending', 'queued', 'assigned', 'running',
                          'succeeded', 'failed', 'cancelled', 'skipped', 'lost')),
    reason            text NOT NULL DEFAULT '',
    attempt           integer NOT NULL DEFAULT 0,
    max_attempts      integer NOT NULL DEFAULT 3,
    retry_running     boolean NOT NULL DEFAULT true,
    runner_id         uuid,
    lease_seq         bigint NOT NULL DEFAULT 0,
    lease_expires_at  timestamptz,
    queued_at         timestamptz,
    started_at        timestamptz,
    finished_at       timestamptz,
    version           bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, run_id, name),
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id),
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id)
);

-- Dispatch reads the oldest queued jobs; partial, so it stays small.
CREATE INDEX jobs_queued ON jobs (org_id, queued_at) WHERE status = 'queued';
-- The lease watcher finds expired leases.
CREATE INDEX jobs_leased ON jobs (lease_expires_at) WHERE status IN ('assigned', 'running');

CREATE TABLE steps (
    org_id       uuid NOT NULL,
    job_id       uuid NOT NULL,
    attempt      integer NOT NULL,
    idx          integer NOT NULL,
    name         text NOT NULL,
    outcome      text CHECK (outcome IN ('success', 'failure', 'skipped', 'cached', 'cancelled')),
    exit_code    integer,
    reason       text NOT NULL DEFAULT '',
    started_at   timestamptz,
    duration_ms  bigint,
    PRIMARY KEY (org_id, job_id, attempt, idx),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id)
);

CREATE TABLE job_outputs (
    org_id    uuid NOT NULL,
    job_id    uuid NOT NULL,
    blob_key  text NOT NULL,
    size      bigint NOT NULL,
    sha256    text NOT NULL,
    PRIMARY KEY (org_id, job_id, blob_key),
    FOREIGN KEY (org_id, job_id) REFERENCES jobs (org_id, id)
);

CREATE TABLE registration_tokens (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    id          uuid NOT NULL,
    pool        text NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    one_time    boolean NOT NULL,
    expires_at  timestamptz,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id)
);

-- Step cache entries, scoped by ref (runner-protocol.md, section 8).
CREATE TABLE cache_entries (
    org_id       uuid NOT NULL,
    project_id   uuid NOT NULL,
    scope        text NOT NULL,
    key          text NOT NULL,
    blob_key     text NOT NULL,
    size         bigint NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_hit_at  timestamptz,
    PRIMARY KEY (org_id, project_id, scope, key),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id)
);

-- Server-wide secrets, such as the key that signs blob URLs. Not org data.
CREATE TABLE server_keys (
    name        text PRIMARY KEY,
    secret      bytea NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now()
);
