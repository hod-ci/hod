-- Published components (docs/design/components.md, section 8).
SET LOCAL lock_timeout = '5s';

-- Each org's component policy, as JSON text: seeded from the server's
-- [components] on every start (source 'config'); 'api' rows stay.
CREATE TABLE component_policies (
    org_id      uuid NOT NULL REFERENCES orgs (id) ON DELETE CASCADE,
    source      text NOT NULL CHECK (source IN ('config', 'api')),
    policy      text NOT NULL,
    updated_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, source)
);

-- Components the server has fetched for an org, by manifest digest: the
-- files layer is in blob storage under <org>/components/<hex>. first_seen
-- is the cooldown's clock for signatures that carry no time.
CREATE TABLE component_artifacts (
    org_id        uuid NOT NULL REFERENCES orgs (id) ON DELETE CASCADE,
    digest        text NOT NULL,
    repository    text NOT NULL,
    files_digest  text NOT NULL,
    files_size    bigint NOT NULL,
    first_seen    timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, digest)
);

-- Whose signature an org accepted on a component, so a run doesn't fetch
-- and verify the signatures again; checked against the org's policy of the
-- day on every use.
CREATE TABLE component_verifications (
    org_id       uuid NOT NULL REFERENCES orgs (id) ON DELETE CASCADE,
    digest       text NOT NULL,
    signer       text NOT NULL,
    signed_at    timestamptz,
    verified_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, digest),
    FOREIGN KEY (org_id, digest) REFERENCES component_artifacts (org_id, digest) ON DELETE CASCADE
);

-- A secret released only to steps running one of these published
-- components (the seal); empty for any step granted it.
ALTER TABLE secrets ADD COLUMN components text[] NOT NULL DEFAULT '{}';
