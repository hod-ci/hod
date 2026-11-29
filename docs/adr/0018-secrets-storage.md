# 0018. Secrets are encrypted in the server, with a key per value

**Status:** Accepted · **Date:** 2026-11-25, revised 2026-11-26 (S3: key ring, current value only)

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
- **`aws-lc-rs` is already compiled into `kiln-server`** (object_store, rustls's default). `ring` 0.17 gets security-only maintenance from the rustls team; Kiln later dropped it, leaving `aws-lc-rs` as its one crypto library (KIL-140).
- **Outside CI, key rotation is a key ring** (Tink, Kubernetes, Rails, Vault, Cloud KMS): one primary key encrypts, every listed key decrypts, and data is moved to the primary as a separate step. Two lessons go with it. Vault says to rewrap and check nothing is left under an old key before retiring it; a Drupal module lost data skipping that check. Tink says to give every server a new key before making it primary: a server that seals with a key the others lack breaks them.
- **Concourse and Woodpecker rewrap at startup;** Vault, Kubernetes, Tink, Rails and GitLab rewrap on an explicit command.
- **AES-GCM doesn't commit to its key** ("invisible salamanders"): one ciphertext can open under two keys. The AWS Encryption SDK adds a commitment for that; the attack needs someone who knows both keys.
- **Key files:** no guidance puts a key's value in the environment. systemd's `LoadCredential=` and Kubernetes Secrets deliver files; OpenSSH refuses private keys others can read.

## Decision
- **Encrypt in the Kiln server process; Postgres stores only ciphertext.** No `pgcrypto`.
- **Envelope encryption with a data key per value.** A fresh random 256-bit key encrypts one value once with AES-256-GCM (`aws-lc-rs`, `RandomizedNonceKey`), so a nonce can never repeat under a key. The data key is wrapped by a key-encryption key (KEK), also with AES-256-GCM: AES Key Wrap (RFC 3394) takes no associated data. It is stored with its `kek_id` and a `format` number (1), so the algorithm can change later without guessing.
- **Only the current value is kept.** A secret is one row; a new value replaces the ciphertext and counts the version up. Nothing would ever decrypt an old version, and fewer ciphertexts are less to steal. The release audit records the version.
- **Associated data** binds the value to org, project, name and version, and binds the wrapped key to the same context plus `kek_id`. The server builds both from the request, not from columns it read.
- **No key commitment.** Every data key is random and only ever stored wrapped by a KEK an attacker doesn't have, so no one can choose two keys for one ciphertext.
- **The KEK is behind an async `KeyWrap` trait.** v1 reads key files named in the server config: one line of base64 holding 32 bytes, refused if its group or others can read it (`kiln-server generate-key FILE` writes one, mode 0600). The `kek_id` is a hash of the key. KMS backends (AWS KMS with an encryption context, GCP KMS, Vault Transit) come later behind the same trait, as a cargo feature.
- **A key ring, rotated by command.** `secrets.key_file` is the primary key and seals; `secrets.old_key_files` only open. `kiln-server rotate-key` rewraps every data key with the primary (values aren't re-encrypted) and reports rows it couldn't, such as a row moved to another secret. It is a command, not a startup step, because with several servers the first to start would rewrap with a key the others don't have yet. The server refuses to start if secrets exist and no key is configured, or if a row's key isn't in the ring; it warns while old keys still wrap data keys, and when an old key wraps none.
- **Values are write-only** through the API and CLI. Plaintext is held in `secrecy` types and data keys in `zeroize::Zeroizing`. The server and the runner's supervisor set `PR_SET_DUMPABLE` to 0.

## Consequences
- Database logs, WAL, replicas, dumps and backups never contain a secret, whatever logging an admin turns on.
- Losing the key file loses every secret. Admins must back it up apart from the database, and the docs say so.
- Rotation doesn't undo a leak: an old key still opens old backups. After a key may have leaked, the secrets themselves must be changed too; the docs say so.
- Old ciphertexts aren't kept, so a database writer can't roll a secret back from the database alone; one with an old backup can restore that row, and the release audit's versions show it.
- A self-hosted install has the key on the server's disk, so a full server compromise reveals every secret. A KMS backend is the answer for installs where that matters, and for the hosted service.
- Encryption lives in `kiln-server` and `kiln-store` (AGPL). The CLI links none of it.
