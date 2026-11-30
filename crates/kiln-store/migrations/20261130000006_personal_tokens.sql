-- Personal tokens, `kiln login` through the browser and step-up
-- re-authentication (design/auth.md, section 6; phase A3).
SET LOCAL lock_timeout = '5s';

-- A user's `kpat_` token: one org, a role cap, an expiry. Stored only as
-- the SHA-256 of the token. Tied to the membership, so leaving the org
-- (or a role rule taking the role away) deletes it.
CREATE TABLE personal_tokens (
    org_id        uuid NOT NULL,
    id            uuid NOT NULL DEFAULT uuidv7(),
    user_id       uuid NOT NULL,
    name          text NOT NULL,
    role          text NOT NULL CHECK (role IN ('read', 'run', 'manage', 'owner')),
    token_hash    bytea NOT NULL UNIQUE,
    created_at    timestamptz NOT NULL DEFAULT kiln_now(),
    expires_at    timestamptz NOT NULL,
    -- Written at most once a minute.
    last_used_at  timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, user_id) REFERENCES org_members (org_id, user_id) ON DELETE CASCADE
);
CREATE INDEX personal_tokens_by_member ON personal_tokens (org_id, user_id);

-- A token `kiln login` asked for and the user approved in the browser:
-- the CLI trades the code and its PKCE verifier for the token, once,
-- within a minute. Found by the code alone, like the web UI's login codes.
CREATE TABLE cli_codes (
    code_hash       bytea PRIMARY KEY,
    org_id          uuid NOT NULL,
    user_id         uuid NOT NULL,
    name            text NOT NULL,
    role            text NOT NULL CHECK (role IN ('read', 'run', 'manage', 'owner')),
    -- How long the token will last, from the trade.
    days            integer NOT NULL CHECK (days > 0),
    -- base64url SHA-256 of the CLI's verifier (S256).
    pkce_challenge  text NOT NULL,
    expires_at      timestamptz NOT NULL,
    FOREIGN KEY (org_id, user_id) REFERENCES org_members (org_id, user_id) ON DELETE CASCADE
);
CREATE INDEX cli_codes_by_member ON cli_codes (org_id, user_id);

-- The longest a personal token in the org may last.
ALTER TABLE orgs ADD COLUMN token_max_days integer NOT NULL DEFAULT 365
    CHECK (token_max_days > 0);

-- The provider a session signed in through, so step-up can send the user
-- back to it. NULL for sessions from login codes or the admin token.
ALTER TABLE ui_sessions ADD COLUMN provider text;

-- A sign-in that re-authenticates for step-up: the provider is asked to
-- sign the user in again, and the callback checks it did.
ALTER TABLE login_attempts ADD COLUMN reauth boolean NOT NULL DEFAULT false;
