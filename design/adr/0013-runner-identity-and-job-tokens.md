# 0013. Runner identity is a key pair; jobs get tokens of their own

**Status:** Accepted · **Date:** 2026-11-22

## Context
Before this decision, a runner exchanged the server's one `KILN_RUNNER_TOKEN` for a random bearer credential that lasted 30 days and was never renewed. Jobs had no credentials at all, so repositories had to be public. A runner that registered again lost the jobs it was running, because they belonged to its old ID.

Current practice in other CI systems (researched 2026-11-22):
- **GitHub Actions:** the runner makes an RSA key pair and registers the public half. It gets short-lived OAuth access tokens by signing a JWT assertion (`.credentials_rsaparams`, `VssOAuthJwtBearerAssertion` in `actions/runner`). Ephemeral runners use single-use just-in-time configs.
- **GitLab:** shared registration tokens are disabled since 17.0. Each runner has its own `glrt-` token, which can expire and be rotated. `CI_JOB_TOKEN` is per job.
- **Buildkite:** agent tokens are scoped by cluster and queue. Each job gets a `bktx_` token that stops working when the job ends. Job acquisition tokens (`bkjat_`) let an ephemeral agent take one job without the long-lived agent token ever reaching it.
- **Forgejo Actions:** runner tokens are stored salted and hashed.

## Decision
- **Registration tokens** (`kiln_reg_…`) belong to one org and one pool.
  - An admin creates them through the API, either reusable or one-time, with an optional expiry.
  - The server's `KILN_RUNNER_TOKEN` remains as a bootstrap token for the pool `default`.
- **A runner's identity is an Ed25519 key pair.**
  - The runner generates the key and sends the public half with `RegisterRunner`.
  - It keeps the private half in its state directory, readable only by its own user. An ephemeral runner keeps it in memory.
  - The private key never leaves the machine.
- **Access tokens** (`kiln_runner_…`, valid 1 h) authenticate the runner's RPCs. The runner gets one with `GetAccessToken`, which takes a JWT (RFC 7523) signed with its key:
  - `iss` and `sub` are the runner ID, and `aud` is the server's public URL;
  - `exp` is at most 5 minutes away;
  - its `jti` is remembered until then, so an assertion can't be replayed.

  A leaked access token is useless after an hour, and a new one needs the private key.
- **A runner keeps its identity across restarts.** It registers again only when the server refuses its key, because the runner was deregistered or marked gone.
- **Job tokens** (`kiln_job_…`) are issued with each assignment.
  - A token is valid only while its job is assigned or running under that lease: ending or requeueing the job revokes it.
  - It authenticates the job's RPCs (events, completion, cache, uploads, OIDC tokens through `MintIdentity`), which take no other credential, and its clone through the server (ADR-0014). `CompleteJob` still takes it for a few minutes after the job ended, so a retry after a lost reply is answered.
  - The supervisor holds it. The job process never sees it.
- **Push tokens** (`kiln_push_…`) are issued to the steps of a job that are granted `push:` (ADR-0014).
- **Every token is random and stored only as a SHA-256 hash.** Tokens are opaque rather than JWTs:
  - one indexed lookup checks a token;
  - revoking one is a row change, with no deny list;
  - no signing key has to be managed for them.

  Kiln's OIDC tokens for clouds are separate signed JWTs ([ADR-0019](0019-oidc-issuer.md)).
- **One format for every token** (`kiln_auth::token`), the shape GitHub, npm and Cloudflare use, as the ASF draft standard for scannable secret tokens writes it down:

  ```
  kiln_(reg|runner|job|push|sess|login|cli|pat|inv)_[0-9A-Za-z]{43}[0-4][0-9A-Za-z]{5}
  ```

  - **`kiln_` and the kind** let secret scanners, and people, recognise a leaked Kiln token and what it unlocks. The kinds are `reg`, `runner`, `job` and `push` here, the web UI's `sess` and `login` (rest-api.md section 7), and `kiln login`'s `cli` and personal `pat` tokens (auth.md section 6). A lone `k` named nobody.
  - **`_`, not `-`**, so a double-click selects the whole token and `\w+` matches it.
  - **The body** is 32 random bytes (256 bits) as fixed-width base62: 43 characters, since 62^43 > 2^256.
  - **The last 6 characters** are the CRC-32 (IEEE) of the 43 body characters, in base62 (the ASF rule: its test vector, 27 zeros, gives `2MvMGi`). The server checks the format before every lookup (except for the operator's own `KILN_RUNNER_TOKEN`, which is any string of 32+ characters), and scanners can drop look-alikes offline. The checksum proves nothing, since anyone can compute one: the token's hash is what counts.

## Consequences
- A runner restart no longer loses its running jobs, and a long job can finish even if its runner's access token lapsed.
- Runners need a writable state directory. Containerised runners should mount a volume for it, or run as ephemeral runners.
- Each runner makes one extra call an hour, and the server keeps a small table of recent `jti`s.
- `SyncResponse` no longer carries credentials.
- Admins manage registration tokens with `kiln runner tokens`, and remove runners with `DELETE /api/v1/orgs/{org}/runners/{id}`.
- Not yet: binding a one-time token to one specific job, which needs an autoscaler; signed job payloads; encrypting secrets to the runner's key.
