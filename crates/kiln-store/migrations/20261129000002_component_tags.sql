-- Which digest a component's version tag pointed at when the server first
-- checked a kiln.lock entry naming it (bug sweep 2026-11-29, #13): the
-- lock's version must be the digest's, or a version block or a uses:
-- range could be passed by editing the version alone. Tags don't move
-- (publish refuses an existing one), so the first check stands.
SET LOCAL lock_timeout = '5s';

CREATE TABLE component_tags (
    org_id      uuid NOT NULL REFERENCES orgs (id) ON DELETE CASCADE,
    repository  text NOT NULL,
    version     text NOT NULL,
    digest      text NOT NULL,
    checked_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, repository, version)
);
