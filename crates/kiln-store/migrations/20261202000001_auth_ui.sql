-- What the auth pages of the web UI need (design/auth.md, phase A4):
-- invite links, when users last signed in, and the claims of a session's
-- sign-in for trying a role rule. The audit log's index is in ..._02.
SET LOCAL lock_timeout = '5s';

-- An invite link: whoever opens it, signed in, joins the org with `role`.
-- Stored only as the SHA-256 of its `kiln_inv_` secret. It works `max_uses`
-- times until `expires_at`, unless revoked first.
CREATE TABLE org_invites (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    id          uuid NOT NULL DEFAULT uuidv7(),
    token_hash  bytea NOT NULL UNIQUE,
    role        text NOT NULL CHECK (role IN ('owner', 'member', 'viewer')),
    max_uses    integer NOT NULL CHECK (max_uses > 0),
    uses        integer NOT NULL DEFAULT 0 CHECK (uses >= 0),
    expires_at  timestamptz NOT NULL,
    -- Who made it; NULL for the admin token, or a user since deleted.
    created_by  uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT kiln_now(),
    revoked_at  timestamptz,
    PRIMARY KEY (org_id, id)
);
-- Deleting a user clears their name from the invites they made.
CREATE INDEX org_invites_by_creator ON org_invites (created_by);

-- When the user last signed in through a provider.
ALTER TABLE users ADD COLUMN last_sign_in_at timestamptz;

-- The claims the provider gave at the sign-in that made the session, so
-- its user can try a role rule on them. Gone with the session.
ALTER TABLE ui_sessions ADD COLUMN claims jsonb;
