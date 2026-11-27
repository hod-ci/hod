-- The server's OIDC signing keys (docs/design/secrets.md, phase S6;
-- ADR-0019). Server-wide: every org's issuer publishes the same key set.
-- The private key is sealed like a secret's value (ADR-0018), so Postgres
-- only holds ciphertext; the public key is stored plain, for the JWKS.
--
-- A key is published from when it is created until it retires, and signs
-- from when it activates: rotation publishes the next key well before it
-- signs, so verifiers that cache the JWKS have it in time.
SET LOCAL lock_timeout = '5s';

CREATE TABLE oidc_keys (
    -- The RFC 7638 thumbprint of the public key: the JWT's `kid`.
    kid           text PRIMARY KEY,
    -- The public key, DER-encoded PKCS#1 RSAPublicKey.
    public_der    bytea NOT NULL,
    -- The private key (PKCS#8), sealed as secrets are.
    format        smallint NOT NULL CHECK (format = 1),
    kek_id        text NOT NULL,
    wrapped_key   bytea NOT NULL,
    ciphertext    bytea NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT kiln_now(),
    activates_at  timestamptz NOT NULL,
    -- When it leaves the JWKS; NULL while it is the newest key.
    retires_at    timestamptz,
    CHECK (retires_at IS NULL OR retires_at >= created_at)
);
CREATE INDEX oidc_keys_by_kek ON oidc_keys (kek_id);
