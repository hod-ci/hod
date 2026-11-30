# 0019. Kiln is an OIDC issuer, one per org, and steps get refreshed token files

**Status:** Accepted · **Date:** 2026-11-27

## Context
Phase S6 of [docs/design/secrets.md](../design/secrets.md) gives steps short-lived identity tokens, so deploys to clouds and Vault need no stored key. The research is [docs/research/oidc.md](../research/oidc.md). It found:

- **Every CI issuer signs per-job JWTs, and delivers them in one of two ways:**
  - **On demand** (GitHub, Buildkite, Forgejo): the job gets a credential that can mint tokens for any audience.
  - **Injected** (GitLab, CircleCI, Jenkins): the audience is fixed in the pipeline.
- **The request credential is a target.** In 2026 Mini Shai-Hulud read `ACTIONS_ID_TOKEN_REQUEST_TOKEN` from runner memory and published malware through its victims' trusted publishing. Megalodon and wfx minted tokens from injected workflows and tried them against every cloud.
- **The most common mistake is the user's:** a trust policy that checks only the issuer, or wildcards over names. Vendors made it worse:
  - one issuer for every customer (GitHub, Buildkite);
  - name-based subjects that could be recycled;
  - fork runs given the target's identity (CircleCI 2023, GitLab CVE-2025-5819);
  - custom subject templates open to claim-order injection (Unit 42).
- **What consumers require:**
  - Azure accepts only RS256.
  - AWS and Azure fetch the JWKS from the issuer over https with a CA-signed certificate; GCP and Vault can take the keys pasted in.
  - GCP refuses a mapped `google.subject` over 127 bytes.
  - Registries and Sigstore trust only hosted CI issuers.

## Decision
- **One issuer per org:** `<oidc.issuer_url>/oidc/<org ID>`, with `oidc.issuer_url` defaulting to the public URL.
  - A policy that forgets `sub` then trusts one org, not every org on the server (CircleCI's design).
  - The discovery document and JWKS are served without authentication, cached for 15 minutes, and built from configuration, never from the `Host` header.
  - `kiln-server oidc export` writes both files for hosting where clouds can reach them (Jenkins's "alternate issuer").
- **RS256 keys, server-wide, in Postgres.** The private half is sealed by the secrets keyring under its own label (ADR-0018), so no secrets key means no issuer.
  - `kid` is the RFC 7638 thumbprint.
  - `kiln-server oidc rotate-key` publishes the next key at once and signs with it 24 hours later; the old key retires an hour after that.
  - `--now` is for a leaked key.
- **`sub` is `org:NAME@ID:project:NAME@ID:ref:REF`,** like GitHub's immutable subjects.
  - IDs keep a renamed or recreated project from matching an old policy; names keep policies readable.
  - Names can't hold the separators, and the ref, which can't hold `:`, goes last.
  - There are no subject templates.
  - The other claims are separate: `org`, `org_id`, `project`, `project_id`, `ref`, `ref_type`, `sha`, `event`, `is_default_branch`, `run_id`, `run_number`, `run_attempt`, `job`, `job_attempt`, `step`.
  - `aud` is always set; there is no `azp`.
- **Tokens live 5 minutes and arrive as files.** `/run/kiln/identity/<name>` is a tmpfs in containers; `$KILN_IDENTITY_TOKEN_FILE` names the first token.
  - The job process fetches each token before its step starts and again at 80% of its lifetime, from the supervisor over the job pipe. The supervisor calls `MintIdentity` with the job token.
  - Nothing in the job holds a credential that can mint, and a stolen file is one audience's token for minutes.
  - The AWS, GCP and Vault tools read a token file natively and re-read it when it changes.
  - Each token is masked before it is written, and recorded in `identity_releases`.
- **`identity:` takes `{ audience }` or a list of `{ name, audience }`,** on a step or a job, like `secrets:`.
- **Forks get no identity.** The server checks this at assignment and again at every mint.
- **Kiln adds no release rule of its own:** the trust policy is the rule.
- **`kiln local run` signs nothing.** Each grant needs `--identity NAME=cmd:…` or `file:…`.

## Consequences
- Deploys to AWS, GCP, Azure and Vault need no stored cloud keys, and docs show a trust policy for each that checks `sub` and `aud`.
- A step that runs longer than 5 minutes keeps a valid token. SDKs that read the token file only once (older aws-sdk-js-v3) must exchange it at the start.
- Registries and Sigstore still need stored secrets.
- A server behind a firewall needs the exported files hosted publicly, and pasted or uploaded keys must be updated on rotation.
- GCP users map shorter claims than the full `sub` (documented).
- Not yet:
  - a supervisor socket for audiences chosen at run time (SPIFFE style);
  - AWS session tags;
  - ES256 as a second key;
  - protected refs in claims;
  - a trust-policy linter.
