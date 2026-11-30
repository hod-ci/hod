---
title: GitHub
description: "Connect Kiln to GitHub as a GitHub App: check runs and re-runs."
---

# GitHub

Kiln runs as a GitHub App: pushes and pull requests start runs, each job shows as a check run, and "Re-run" on GitHub reruns it in Kiln.

```sh
kiln github setup --server https://ci.example.com [--github-org <org>]
```

This registers the App through GitHub's manifest flow, writes `github-app.pem` and `github-app.env` (the `KILN_GITHUB_*` settings for the server), and prints the link that installs the App on your repositories. GitHub must reach the server for webhooks; `--webhook-url` sends them to a relay instead. Pull requests from forks don't run yet.

With `KILN_GITHUB_CLIENT_SECRET` (in `github-app.env`; or `KILN_GITHUB_CLIENT_SECRET_FILE`), people can also sign in with GitHub through the App (see [Users and roles](./users.md)). An App made before sign-in existed needs the callback URL `<KILN_PUBLIC_URL>/login/github/callback` and a client secret, both set in its settings on GitHub, and the `members: read` organization permission, which sign-in needs to read org memberships and teams.

## Upgrading

The server migrates its database when it starts. Before the first release, an upgrade may need a fresh database. From the first release on, migrations only go forward and any newer version can start on an older version's database, even when versions are skipped (KIL-43). Back up Postgres before upgrading: there are no down migrations, so going back means restoring the backup.

## Stopping

On SIGTERM or Ctrl-C the server stops taking connections, ends live log streams and runner long polls at once (`kiln logs -f` and runners reconnect on their own), and gives other requests in flight `KILN_SHUTDOWN_TIMEOUT` (25 s) to finish before it drops them. Give it longer than that before a SIGKILL: Compose's `stop_grace_period` (30 s in `compose.yaml`; `docker stop` alone waits 10 s), or Kubernetes' `terminationGracePeriodSeconds` (30 s by default), which must also cover any `preStop` sleep.

The server also stops, with an error and a non-zero exit, if one of its background loops (webhooks, statuses, leases, schedules, cache and log clean-up) panics or ends: run it under a restart policy (Compose's `restart: unless-stopped`, systemd's `Restart=on-failure`, Kubernetes restarts it anyway). Every loop picks up where it left off from the database.

## TLS

`kiln` and `kiln-runner` refuse plain `http://` to another machine, so tokens never cross a network in the clear. Use https, or `--insecure-http` (`KILN_INSECURE_HTTP`) on a network you trust, as the Compose file does on its own network.

- **On the server:** `KILN_TLS_CERT` and `KILN_TLS_KEY`, so no reverse proxy is needed. Without them it serves plain http, for a proxy in front.
- **On clients:** `--ca-cert FILE` (`KILN_CA_CERT`) trusts a CA besides the system's, for a server with an internal certificate. The runner checks out through the server with it, and passes it on to steps that push.
- **Which roots:** every connection Kiln makes (the CLI and runners to the server; the server to forges, registries and git remotes) trusts the system's CA bundle, as git and curl do, so a company's TLS-inspecting proxy works once its CA is installed there. `SSL_CERT_FILE` and `SSL_CERT_DIR` point elsewhere. A machine with no CA bundle at all (a static `kiln-runner` on a bare host) gets the Mozilla roots built into Kiln instead, with a warning.

## Secrets

The server stores secrets for pipelines (`kiln secret set`, [design/secrets.md](design/secrets.md)) encrypted with a key that never goes into the database ([ADR-0018](adr/0018-secrets-storage.md)). Postgres, its logs, replicas and backups only ever hold ciphertext.

```sh
kiln-server generate-key /etc/kiln/secrets.key     # mode 0600; never replaces a file
KILN_SECRETS_KEY_FILE=/etc/kiln/secrets.key kiln-server
```

- **Back the key up apart from the database.** Without it, stored secrets can't be read; with it and a backup, they all can.
- **Give the file to the server's user only.** The server refuses a key file its group or others can read. With systemd, `LoadCredential=secrets.key:/etc/kiln/secrets.key` and `KILN_SECRETS_KEY_FILE=%d/secrets.key`; on Kubernetes, mount a Secret with `defaultMode: 0400`. The key is never given as a value in the environment.
- **The server won't start** if secrets are stored and no key, or the wrong key, is configured.
- **Rotating the key:**
  1. `kiln-server generate-key new.key`;
  2. set `KILN_SECRETS_KEY_FILE` to the new key and add the old one to `KILN_SECRETS_OLD_KEY_FILES` (or `secrets.key_file` and `secrets.old_key_files` in the config file);
  3. restart every server;
  4. run `kiln-server rotate-key` with the same configuration. It rewraps each secret's data key with the new key (values aren't re-encrypted) and says when no secret needs the old key;
  5. remove the old key. Until then the server warns at startup.

  Rotation doesn't undo a leak: an old key still opens old backups. If a key may have leaked, rotate it and also change the secrets themselves.
- **Releases are audited.** When the server assigns a job, it decrypts each secret the job's steps are granted and sends it to the runner with the job; the `secret_releases` table records which secret (its scope, name and version) went to which job, step and attempt. A job granted a secret it can't have (not set, refused by the secret's rule, or a fork's run) fails with `secret` before it reaches a runner.

## OIDC identity

A step granted `identity: {audience: ...}` gets a short-lived token signed by the server, which AWS, GCP, Azure and Vault trust instead of a stored key ([design/secrets.md](design/secrets.md), phase S6; [ADR-0019](adr/0019-oidc-issuer.md)). It needs the secrets key above: the signing key is stored encrypted with it, made when the server first starts with one.

- **Each org has its own issuer:** `<KILN_OIDC_ISSUER_URL>/oidc/<org ID>`, with the discovery document at `.../.well-known/openid-configuration` and the keys at `.../jwks`. The server logs it at startup. Copy it exactly, with no trailing slash: clouds compare it byte for byte.
- **Clouds must reach it over https,** with a certificate from a public CA. A server they can't reach can host the two files elsewhere: set `KILN_OIDC_ISSUER_URL` (or `oidc.issuer_url`) to, for example, `https://kiln-oidc.s3.amazonaws.com`, run `kiln-server oidc export DIR`, and upload `DIR/oidc/` there, served as `application/json`. GCP can take the JWKS file instead (`--jwk-json-path`), and Vault the keys themselves (`jwt_validation_pubkeys`).
- **The token** is RS256, lives 5 minutes, and is refreshed while the step runs. Its `sub` is `org:<org>@<org ID>:project:<project>@<project ID>:ref:<ref>`, so a renamed or recreated project can't match a policy written for the old one. Its other claims: `org`, `org_id`, `project`, `project_id`, `ref`, `ref_type`, `sha`, `event`, `is_default_branch`, `run_id`, `run_number`, `run_attempt`, `job`, `job_attempt`, `step`. Runs from forks get no token.
- **Never trust the issuer alone.** A trust policy must check `aud` and `sub`; one that checks only the issuer lets every project of the org in. Most OIDC incidents in CI were policies like that.
- **Rotating the signing key:** `kiln-server oidc rotate-key` publishes the next key at once and signs with it 24 hours later; the old key leaves the JWKS an hour after that. Keys uploaded to GCP, pasted into Vault, or exported must be updated within those 24 hours. `--now` is for a leaked key: the new key signs at once and the old one is gone, so tokens it signed stop working. Rotating the secrets key (`kiln-server rotate-key`) rewraps signing keys too. Signing keys never stop the server from starting: if the secrets key they were sealed with is gone, the server makes a new signing key and warns, and pasted or uploaded keys must be updated.
- **Every token is audited** in `identity_releases`: job, attempt, step, grant, audience, `jti` and key.

**AWS** (an IAM OIDC provider for the issuer, audience `sts.amazonaws.com`; the step sets `AWS_ROLE_ARN` and `AWS_WEB_IDENTITY_TOKEN_FILE="$KILN_IDENTITY_TOKEN_FILE"`, which the AWS CLI and SDKs read):

```json
{
  "Effect": "Allow",
  "Principal": { "Federated": "arn:aws:iam::123456789012:oidc-provider/kiln.example.com/oidc/<org ID>" },
  "Action": "sts:AssumeRoleWithWebIdentity",
  "Condition": {
    "StringEquals": {
      "kiln.example.com/oidc/<org ID>:aud": "sts.amazonaws.com",
      "kiln.example.com/oidc/<org ID>:sub": "org:acme@<org ID>:project:web@<project ID>:ref:refs/heads/main"
    }
  }
}
```

**GCP** (a workload identity pool provider for the issuer). GCP refuses a mapped `google.subject` over 127 bytes, which a full `sub` with its IDs often is, so map shorter claims and check the rest in the condition:

```sh
gcloud iam workload-identity-pools providers create-oidc kiln \
  --location=global --workload-identity-pool=kiln \
  --issuer-uri="https://kiln.example.com/oidc/<org ID>" \
  --attribute-mapping="google.subject=assertion.project_id + ':' + assertion.ref,attribute.project_id=assertion.project_id,attribute.ref=assertion.ref" \
  --attribute-condition="assertion.org_id == '<org ID>' && assertion.project_id == '<project ID>' && assertion.ref == 'refs/heads/main'"
```

**Azure** (a federated identity credential on an app registration; Azure matches `iss`, `sub` and `aud` exactly):

```json
{
  "name": "kiln-web-main",
  "issuer": "https://kiln.example.com/oidc/<org ID>",
  "subject": "org:acme@<org ID>:project:web@<project ID>:ref:refs/heads/main",
  "audiences": ["api://AzureADTokenExchange"]
}
```

**Vault** (JWT auth; `vault write auth/jwt/login role=web-main jwt=@"$KILN_IDENTITY_TOKEN_FILE"` in the step):

```sh
vault auth enable jwt
vault write auth/jwt/config oidc_discovery_url="https://kiln.example.com/oidc/<org ID>" \
  bound_issuer="https://kiln.example.com/oidc/<org ID>"
vault write auth/jwt/role/web-main role_type=jwt user_claim=sub token_ttl=15m \
  bound_audiences=vault token_policies=deploy \
  bound_subject="org:acme@<org ID>:project:web@<project ID>:ref:refs/heads/main"
```

Registries' trusted publishing (npm, PyPI, crates.io) and Sigstore's keyless signing trust only a list of hosted CI issuers, so a self-hosted Kiln's tokens don't reach them: use a stored secret.

## Components

Pipelines use published components (`uses: kiln/setup-go@v1`) pinned in
`kiln.lock` ([docs/reference/lock.md](reference/lock.md)). Before a run
compiles, the server fetches each locked digest with its own registry
credentials, caches the files, and checks the org's policy: the source is
allowed, the version isn't blocked, and the signature is the source's.
Runners get the files from the server, never from the registry. `kiln
component update` on a machine logged in to the server resolves through
it, under the same policy.

```toml
[components]
cooldown_days = 3                                  # third-party versions wait this long
prefixes = { "acme/" = "registry.acme.com/ci/" }   # short names; kiln/ is built in
own = ["registry.acme.com/ci/**"]                  # the org's own: no cooldown, runs: job allowed
runs_job = ["ghcr.io/vendor/setup-*"]              # third-party runs: job components allowed
gateway = ["ghcr.io/vendor/guard"]                # guards that may be a job's gateway, besides kiln/*
blocked = ["ghcr.io/vendor/tool@1.2.3", "sha256:…", "ghcr.io/evil/**"]

[[components.sources]]                             # the first match decides
repository = "ghcr.io/vendor/**"
keyless = { issuer = "https://token.actions.githubusercontent.com", identity = "https://github.com/vendor/*/.github/workflows/release.yml@refs/tags/*" }

[[components.sources]]
repository = "registry.acme.com/ci/**"
name = "acme"
key_file = "/etc/kiln/acme-components.pub"         # a P-256 public key, PEM

[[components.registries]]                          # the server's credentials
host = "registry.acme.com"
username = "kiln"
password_file = "/run/secrets/registry-token"
```

- **Globs** are anchored: `*` stays within a `/`-separated segment, `**`
  crosses segments. Identities are matched the same way, never as regexes.
- **`kiln/`** components are signed with the Kiln project key, built into
  Kiln. `kiln_prefix` and `kiln_key_file` point `kiln/` at a mirror signed
  with a key of your own.
- **The cooldown** counts from the signature's proved time, or from when
  the server first saw the version; never from a date the publisher wrote.
- **The policy** is stored per org in Postgres and replaced from this file on
  every start. Blocking a version stops the next run that uses it, even if
  it is already locked.
- **A secret sealed to components** (`kiln secret set DEPLOY_KEY
  --component kiln/deploy`) is released only to steps running one of them,
  and those steps can't set `env:` or `dir:`.
