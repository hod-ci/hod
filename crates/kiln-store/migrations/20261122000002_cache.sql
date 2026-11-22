-- The step and dependency caches (runner-protocol.md, section 8). The table
-- from the initial migration was never written to, so it is replaced.
DROP TABLE cache_entries;

CREATE TABLE cache_entries (
    org_id        uuid NOT NULL,
    project_id    uuid NOT NULL,
    -- The ref scope it was written to, such as refs/heads/main or refs/pull/7.
    scope         text NOT NULL,
    -- Hex SHA-256: the step's cache key, or the dependency cache's exact key.
    key           text NOT NULL,
    kind          text NOT NULL CHECK (kind IN ('step', 'dependency')),
    -- What a dependency cache falls back on (hex SHA-256); '' for steps.
    family        text NOT NULL DEFAULT '',
    blob_key      text NOT NULL UNIQUE,
    size          bigint NOT NULL CHECK (size >= 0),
    sha256        text NOT NULL,
    -- The job that wrote it. No foreign key: entries can outlive their runs.
    job_id        uuid NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, project_id, scope, key),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id),
    CHECK ((kind = 'step') = (family = ''))
);

-- Least recently used first, per scope, for the size cap.
CREATE INDEX cache_entries_lru ON cache_entries (org_id, project_id, scope, last_used_at);
-- The newest entry of a family, for dependency-cache fallbacks.
CREATE INDEX cache_entries_family ON cache_entries (org_id, project_id, family, created_at)
    WHERE kind = 'dependency';
-- Entries unused for too long, for expiry.
CREATE INDEX cache_entries_unused ON cache_entries (last_used_at);
