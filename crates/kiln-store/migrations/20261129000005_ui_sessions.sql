-- The web UI's sessions (rest-api.md, section 7): a browser signs in with
-- a one-time code from `kiln ui`, or with the admin token, and gets a
-- session cookie. Both are kept only as SHA-256 hashes. `admin` is a hash
-- of the admin token that signed the session in, so changing the token
-- ends every session made with the old one.
SET LOCAL lock_timeout = '5s';

CREATE TABLE ui_sessions (
    token_hash    bytea PRIMARY KEY,
    admin         bytea NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT kiln_now(),
    last_used_at  timestamptz NOT NULL DEFAULT kiln_now(),
    expires_at    timestamptz NOT NULL
);

CREATE TABLE ui_login_codes (
    code_hash   bytea PRIMARY KEY,
    admin       bytea NOT NULL,
    expires_at  timestamptz NOT NULL
);
