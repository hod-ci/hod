-- Runner identity (ADR-0013, phase 7): each runner registers an Ed25519
-- public key and gets 1 h access tokens by signing assertions with it.
-- Runners registered before have no key: they are marked gone and register
-- again.
ALTER TABLE runners ADD COLUMN public_key bytea CHECK (octet_length(public_key) = 32);
UPDATE runners SET status = 'gone' WHERE status <> 'gone';
ALTER TABLE runners DROP COLUMN credential_hash, DROP COLUMN credential_expires_at;
-- Assertions name a runner by its ID alone.
CREATE UNIQUE INDEX runners_by_id ON runners (id);

CREATE TABLE runner_access_tokens (
    org_id      uuid NOT NULL,
    token_hash  bytea NOT NULL UNIQUE,  -- SHA-256
    runner_id   uuid NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, runner_id) REFERENCES runners (org_id, id)
);
CREATE INDEX runner_access_tokens_expiry ON runner_access_tokens (expires_at);

-- The jti of every assertion accepted, until it expires, so none is
-- accepted twice.
CREATE TABLE runner_assertions (
    org_id      uuid NOT NULL,
    runner_id   uuid NOT NULL,
    jti         text NOT NULL,
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (org_id, runner_id, jti)
);
CREATE INDEX runner_assertions_expiry ON runner_assertions (expires_at);
