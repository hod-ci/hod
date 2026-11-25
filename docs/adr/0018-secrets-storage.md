# 0018. Secrets are encrypted in the server, with a key per value

**Status:** Accepted · **Date:** 2026-11-25

## Context
Milestone 3 stores secrets on the server ([docs/design/secrets.md](../design/secrets.md)). The research ([docs/research/secrets.md](../research/secrets.md), "Storing secrets on the server") found:

- **Everyone keeps ciphertext in their normal database.** What differs is how far the key is from it:
  - GitLab keeps it in a file outside the database, `db_key_base`, and rotating it is a project of its own;
  - GitHub keeps a root key in Vault and derives a key per column;
  - Jenkins keeps `master.key` on the same disk as the credentials.
  - In CircleCI's 2023 breach the encryption keys were taken with the data.
- **PostgreSQL 18 has no transparent data encryption in core.**
- **`pgcrypto` encrypts inside Postgres,** so the key and the plaintext arrive in every query. Postgres logs bound values in full by default whenever it logs a statement (`log_parameter_max_length = -1`), so turning on slow-query logging would write secrets to disk.
- **AES-GCM with random 96-bit nonces is capped at 2^32 encryptions per key** (NIST SP 800-38D).
- **Associated data stops ciphertexts being moved between rows,** but only if the application builds it from what it asked for, not from the row it read back. Tink's envelope encryption had a hole where the wrapped key's metadata was unauthenticated.
- **`aws-lc-rs` and `ring` 0.17 are both already compiled into `kiln-server`.** rustls defaults to `aws-lc-rs`. `ring` gets security-only maintenance from the rustls team.

## Decision
- **Encrypt in the Kiln server process; Postgres stores only ciphertext.** No `pgcrypto`.
- **Envelope encryption with a data key per secret version.** A fresh random 256-bit key encrypts one value once with AES-256-GCM (`aws-lc-rs`, `RandomizedNonceKey`), so a nonce can never repeat under a key. The data key is wrapped by a key-encryption key (KEK) and stored with its `kek_id`.
- **Associated data** binds the value to org, project, name and version, and binds the wrapped key to the same context plus `kek_id`. The server builds both from the request, not from columns it read.
- **The KEK is behind a `KeyWrap` trait.** v1 reads a 32-byte key file (mode 0600) named in the server config. KMS backends (AWS KMS with an encryption context, GCP KMS, Vault Transit) come later behind the same trait, as a cargo feature. The server refuses to start if secrets exist and the key is missing. Rotation rewraps data keys only.
- **Values are write-only** through the API and CLI. Plaintext is held in `secrecy::SecretBox`. The server and the runner's supervisor set `PR_SET_DUMPABLE` to 0.

## Consequences
- Database logs, WAL, replicas, dumps and backups never contain a secret, whatever logging an admin turns on.
- Losing the key file loses every secret. Admins must back it up apart from the database, and the docs say so.
- Someone who can write to the database can roll a secret back to an older version's ciphertext. The release audit records versions, so it can be detected, not prevented.
- A self-hosted install has the key on the server's disk, so a full server compromise reveals every secret. A KMS backend is the answer for installs where that matters, and for the hosted service.
- Encryption lives in `kiln-server` and `kiln-store` (AGPL). The CLI links none of it.
