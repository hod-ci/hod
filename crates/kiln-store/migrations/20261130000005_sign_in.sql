-- Signing in through identity providers (docs/design/auth.md, section 5;
-- phase A2).
SET LOCAL lock_timeout = '5s';

-- A sign-in under way: made by GET /login/<provider>, used up by its
-- callback. Kept here, not in a cookie, so any server can finish it. Only
-- hashes of the state and of the browser's `kiln_login` cookie are kept;
-- the callback needs both, so a callback link sent to someone else
-- doesn't sign them in (login CSRF).
CREATE TABLE login_attempts (
    state_hash     bytea PRIMARY KEY,
    browser_hash   bytea NOT NULL,
    provider       text NOT NULL,
    -- The PKCE verifier and the OIDC nonce, sent to the provider only in
    -- the token request and as the ID token's nonce.
    pkce_verifier  text NOT NULL,
    nonce          text NOT NULL,
    -- Where the browser goes after: a path on this server.
    return_to      text NOT NULL,
    expires_at     timestamptz NOT NULL
);

-- When the session's user last proved who they are to the provider, for
-- step-up re-authentication (phase A3). Sessions from login codes or the
-- admin token count from their start; NULL in sessions made before this
-- column, which also count from their start (created_at).
ALTER TABLE ui_sessions ADD COLUMN authenticated_at timestamptz;

-- The org's role rule: CEL over a sign-in's claims, giving `owner`,
-- `member`, `viewer` or "" (auth.md, section 5).
ALTER TABLE orgs ADD COLUMN role_rule text;

-- A server admin because config names one of the user's identities
-- (`[auth] server_admins`). Set at sign-in and reconciled with config at
-- every start, apart from `server_admin`, which the API grants.
ALTER TABLE users ADD COLUMN config_admin boolean NOT NULL DEFAULT false;

-- The Kiln user behind a run: the one who triggered it by hand, or who
-- linked the forge account that pushed. Not a reference: the run keeps it
-- when the user goes.
ALTER TABLE runs ADD COLUMN actor_user_id uuid;

-- A role the org's rule gave a member who also has a manual grant: they get
-- the higher of the two (auth.md, section 5). A member whose only role
-- comes from the rule has a `source = 'rule'` row instead, and no
-- rule_role.
ALTER TABLE org_members ADD COLUMN rule_role text
    CHECK (rule_role IN ('owner', 'member', 'viewer'));

-- The role a member has: the higher of `role` and `rule_role`.
CREATE FUNCTION kiln_org_role(role text, rule_role text) RETURNS text
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    RETURN CASE
        WHEN rule_role IS NULL THEN role
        WHEN array_position(ARRAY['viewer', 'member', 'owner'], rule_role)
           > array_position(ARRAY['viewer', 'member', 'owner'], role) THEN rule_role
        ELSE role
    END;
