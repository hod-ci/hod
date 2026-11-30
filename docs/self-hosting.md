# Self-hosting

Kiln's server isn't ready for other people yet. This is how it runs today, for development and for early testing.

A Kiln install has three parts:

- **`kiln-server`**: plans runs, schedules jobs, keeps logs and caches, and talks to forges.
- **Postgres**: all of the server's state ([ADR-0008](../design/adr/0008-postgres.md)).
- **Runners** (`kiln-runner`, started with `kiln runner start`): run the jobs, on any machine that can reach the server.

## Quick start

```sh
cp .env.example .env          # set KILN_ADMIN_TOKEN and KILN_RUNNER_TOKEN (openssl rand -hex 32)
docker compose up --build     # Kiln, a runner and Postgres
curl localhost:8080/readyz    # ok
```

Start a run by hand:

```sh
kiln login http://localhost:8080   # asks for the admin token; saved in ~/.config/kiln/hosts.yaml
kiln run trigger --repo https://github.com/acme/app --sha <full SHA> [--ref main]
kiln run list                # recent runs
kiln logs app#1 -f            # follow a run's job logs until it ends
kiln run cancel app#1
kiln run rerun app#1         # rerun its failed jobs as attempt 2 (--all: every job)
kiln webhook deliveries      # webhook deliveries, and the run (or reason) of each
```

In a checkout of a repository the server builds, the CLI works out the project from the `origin` remote, and the branch and commit from git, so most commands need no arguments:

```sh
git push && kiln watch        # follow the run of HEAD (waiting for its webhook), exit with its result
kiln view                     # the newest run on this branch: its jobs, and where failed ones failed
kiln logs --job test          # its log
kiln run rerun               # rerun its failed jobs
kiln run trigger             # a manual run of HEAD on this branch
kiln run list -o json        # this project's runs, as the REST API's JSON (-o yaml too); --all for the org
```

Outside a checkout, a command that needs a run offers a list of recent ones on a terminal, and when piped says which to pass; it never waits for input.

`kiln run trigger` asks the server for a manual run. The server fetches `.kiln/pipeline.yaml` at that commit, compiles it, and stores the run with its jobs. The project is created on the first trigger for a repository URL, and the ref defaults to the repository's default branch. `kiln login` saves the server and its token (mode 0600) and makes it the current server; `kiln logout` forgets it. `--server` or `KILN_SERVER`, and `KILN_TOKEN`, win over what's saved, so CI sets those instead. Scripts can log in with `echo $TOKEN | kiln login URL --with-token`.

## Configuration

The server reads environment variables, or a TOML file with `kiln-server --config FILE` (or `KILN_CONFIG`); environment variables override the file.

| Variable | Default | |
|---|---|---|
| `DATABASE_URL` | (required) | Postgres 18+ ([Database](#database)) |
| `KILN_DATABASE_MAX_CONNECTIONS` | `16` | The connection pool's size |
| `KILN_DATABASE_STATEMENT_TIMEOUT` | `30s` | Postgres cancels a statement that runs longer |
| `KILN_DATABASE_LOCK_TIMEOUT` | `10s` | A statement fails if it waits longer for a lock |
| `KILN_ADMIN_TOKEN` | (required) | 32+ characters |
| `KILN_RUNNER_TOKEN` | | Bootstrap token runners register with; 32+ characters. Changing or unsetting it revokes the old one at the next start, and it follows `KILN_ORG` |
| `KILN_LISTEN` | `0.0.0.0:8080` | |
| `KILN_PUBLIC_URL` | | The URL forges and runners reach the server at |
| `KILN_STORAGE` | `file:///var/lib/kiln/blobs` | Or `s3://bucket/prefix` |
| `KILN_ORG` | `default` | |
| `KILN_GIT_PROTOCOLS` | `https` | URL schemes the server may fetch repositories with; `http` and `file` only for trusted setups and tests. Kiln speaks git itself (gitoxide) over `http` and `https`; `file` runs `git-upload-pack` and `ssh` runs `ssh`, which the image doesn't have |
| `KILN_CACHE_SCOPE_LIMIT` | `10G` | Size cap per cache scope |
| `KILN_CACHE_KEEP_DAYS` | `7` | Cache entries unused for this long are deleted |
| `KILN_JOB_FILES_LIMIT` | `10G` | Size cap on a job's `files:` archives, in all |
| `KILN_LOG_LIMIT` | `100M` | Size cap on a job attempt's log: past it the job fails with `log_limit`, keeping what it printed before |
| `KILN_JOB_TIMEOUT` | `6h` | How long a job without `timeout:` may run (a duration: `90m`, `1d12h`) |
| `KILN_MAX_JOB_TIMEOUT` | | The longest any job may run, whatever its `timeout:`; no cap by default |
| `KILN_SHUTDOWN_TIMEOUT` | `25s` | How long a stopping server waits for requests in flight ([Stopping](#stopping)) |
| `KILN_TLS_CERT`, `KILN_TLS_KEY` | | PEM files to serve https; reloaded on SIGHUP ([TLS](#tls)) |
| `KILN_SECRETS_KEY_FILE` | | The key stored secrets are encrypted with; without it, none can be stored ([Secrets](#secrets)) |
| `KILN_SECRETS_OLD_KEY_FILES` | | Old keys, comma-separated, until `kiln-server rotate-key` has moved off them |
| `KILN_RUNNER_DOWNLOADS` | `/usr/share/kiln/runners` in the image | The `kiln-runner` builds the server hands out ([Runners](#runners)) |
| `KILN_OIDC_ISSUER_URL` | `KILN_PUBLIC_URL` | Where clouds fetch the OIDC discovery document and JWKS ([OIDC identity](#oidc-identity)) |
| `KILN_FORGEJO_*` | | [Forgejo](#forgejo-and-gitea) |
| `KILN_GITLAB_*` | | [GitLab](#gitlab) |
| `KILN_GITHUB_*` | | [GitHub](#github) |
| `RUST_LOG` | `info` | Log level |
| `KILN_LOG_FORMAT` | | `json` for JSON logs |

## Database

Kiln needs Postgres 18 or newer, and refuses to start on an older one. Every server shares the same database ([ADR-0008](../design/adr/0008-postgres.md)).

- **Connections.** Each server uses up to `KILN_DATABASE_MAX_CONNECTIONS`, plus one for each background loop holding its lock (at most 7) and one that listens for notifications. Set Postgres's `max_connections` to cover every server.
- **Poolers.** Kiln listens for notifications (`LISTEN`) and holds session advisory locks, so PgBouncer must run in session mode, or the server must connect to Postgres directly. Transaction pooling breaks both.
- **Timeouts.** Every connection has `statement_timeout`, `lock_timeout` and a one-minute `idle_in_transaction_session_timeout`. Migrations run without them. Connections are named `kiln-server` in `pg_stat_activity`.
- **Health.** Two queries show whether vacuum keeps up. The tables Kiln updates often should show mostly HOT updates and few dead rows:

  ```sql
  SELECT relname, n_tup_upd, n_tup_hot_upd, n_dead_tup, last_autovacuum, total_autovacuum_time
  FROM pg_stat_user_tables
  WHERE relname IN ('jobs', 'job_attempts', 'job_leases', 'log_chunks', 'runners')
  ORDER BY n_dead_tup DESC;
  ```

  A `job_leases` with `n_tup_hot_upd` well below `n_tup_upd`, or `n_dead_tup` growing between runs of autovacuum, points at a long-running transaction holding vacuum back (`SELECT pid, xact_start, state, query FROM pg_stat_activity WHERE xact_start < now() - interval '5 minutes'`).

## Runners

The runner is its own binary, `kiln-runner` ([ADR-0007](../design/adr/0007-rust.md)). The Compose runner is the image's (`kiln-runner start`): it starts job containers on the host's Docker through its socket, and keeps workspaces in `/var/lib/kiln-runner`. More runners can run on any Linux machine that reaches the server:

```sh
KILN_RUNNER_TOKEN=<token> kiln runner start --server https://ci.example.com
```

`kiln runner start` runs `kiln-runner start` with the rest of its arguments, and the server and TLS settings `kiln login` saved. See `kiln runner start --help` (or [docs/reference/runner.md](reference/runner.md)) for `--labels`, `--slots` and `--network host`. A runner also reads `KILN_GIT_PROTOCOLS` (`--git-protocols`, `https` by default): the URL schemes it may fetch jobs' repositories with.

- **Getting kiln-runner.** `kiln runner start` uses a `kiln-runner` on `PATH`. Without one, it installs the server's own build into `~/.local/share/kiln/runners`, after asking on a terminal; in scripts and services, run `kiln runner install` first. Each server hands out the builds of its own version, for x86_64 and aarch64 Linux, at `GET /api/v1/runner-downloads` (no token needed). The image has them in `/usr/share/kiln/runners/<target>/kiln-runner`; point `KILN_RUNNER_DOWNLOADS` at another directory laid out the same way. The release archives (`kiln-runner-<version>-<target>.tar.gz`) and the image's `/usr/local/bin/kiln-runner` work too, with `kiln-runner start --server URL` directly. An installed runner doesn't update itself: after upgrading the server, restart it with `kiln runner start` to install and run the new build. That asks on a terminal; a service runs `kiln runner install` before each start (systemd's `ExecStartPre=-…`, so a server that's down doesn't stop it), or it stops at the new version until someone does.
- **What runner machines need.** Docker, for job containers. Not git: the runner checks out jobs' commits itself. Jobs on the host executor that call git need it there, like any other tool they use.

- **Registration tokens.** `kiln runner tokens create [--pool P] [--one-time] [--expires-in 7d]`.
- **Identity.** A runner registers once and keeps its identity, an Ed25519 key, in `--state-dir` (`~/.local/state/kiln/runner`), so it needs the registration token only the first time ([ADR-0013](../design/adr/0013-runner-identity-and-job-tokens.md)). An admin removes a runner with `DELETE /api/v1/orgs/{org}/runners/{id}`.
- **Ephemeral runners.** `kiln runner start --ephemeral` takes one job and exits, keeping its key in memory. With a one-time token, no long-lived secret stays on the machine.
- **Docker in jobs.** Jobs with `docker: true` get a Docker daemon of their own in a privileged container, and only run on runners started with `--allow-docker` ([ADR-0012](../design/adr/0012-docker-in-jobs.md)). The Compose runner allows it.
- **Lost jobs.** If a runner crashes or loses its network, its job goes back to the queue once its lease expires (about a minute), up to three attempts.
- **Host jobs and secrets.** Jobs that run on the host (macOS and Windows runners, `runs-on: [macos]` without an image) share the runner's OS user. A host job that has secrets runs alone on its runner, whatever its `--slots`. A host job without secrets can still run beside a Docker job that has some and reach its container through Docker: if that matters, keep host jobs on runners of their own (`--labels`).

## Forgejo and Gitea

Forgejo (or Gitea) can start runs on every push and pull request, and shows a status per job on the commit ([forges.md](../design/forges.md)).

1. Set `KILN_FORGEJO_URL`, `KILN_FORGEJO_TOKEN` (an API token that may write commit statuses) and `KILN_FORGEJO_WEBHOOK_SECRET` (32+ characters).
2. Add a webhook to the repository: URL `<KILN_PUBLIC_URL>/api/v1/orgs/default/webhooks/forgejo`, content type JSON, that secret, push and pull request events.

The pipeline's `on:` decides which events start runs. `kiln webhook deliveries` shows what each webhook did, and why one started no run. Repositories may be private: the server reads them with its token, and runners clone through the server, so the token never leaves it ([ADR-0014](../design/adr/0014-git-through-the-server.md)). Pull requests from forks don't run yet.

## GitLab

GitLab (gitlab.com or self-managed) can start runs on pushes, tags and merge requests, and shows a status per job on the commit ([forges.md](../design/forges.md), section 9).

1. Set `KILN_GITLAB_URL`, `KILN_GITLAB_TOKEN` (an access token with the `api` and `read_repository` scopes) and `KILN_GITLAB_SIGNING_TOKEN` (`whsec_` and the base64 of 32 random bytes, such as `echo whsec_$(head -c32 /dev/urandom | base64)`). GitLab before 19.0 has no signing tokens: set `KILN_GITLAB_WEBHOOK_SECRET` (32+ characters) instead.
2. Add a webhook to the project or group: URL `<KILN_PUBLIC_URL>/api/v1/orgs/default/webhooks/gitlab`, that signing token (or secret token), and the push, tag push and merge request events.

Projects may be private: runners clone through the server, so the token never leaves it. Merge requests from forks don't run yet.

## GitHub

Kiln runs as a GitHub App: pushes and pull requests start runs, each job shows as a check run, and "Re-run" on GitHub reruns it in Kiln ([ADR-0015](../design/adr/0015-github-app.md)).

```sh
kiln github setup --server https://ci.example.com [--github-org <org>]
```

This registers the App through GitHub's manifest flow, writes `github-app.pem` and `github-app.env` (the `KILN_GITHUB_*` settings for the server), and prints the link that installs the App on your repositories. GitHub must reach the server for webhooks; `--webhook-url` sends them to a relay instead. Pull requests from forks don't run yet.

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

The server stores secrets for pipelines (`kiln secret set`, [design/secrets.md](../design/secrets.md)) encrypted with a key that never goes into the database ([ADR-0018](../design/adr/0018-secrets-storage.md)). Postgres, its logs, replicas and backups only ever hold ciphertext.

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

A step granted `identity: {audience: ...}` gets a short-lived token signed by the server, which AWS, GCP, Azure and Vault trust instead of a stored key ([design/secrets.md](../design/secrets.md), phase S6; [ADR-0019](../design/adr/0019-oidc-issuer.md)). It needs the secrets key above: the signing key is stored encrypted with it, made when the server first starts with one.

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

## Web UI

The server serves the web UI at its root, `http://localhost:8080/` in the quick start: the org's projects and latest runs, kept live as they change ([ui.md](../design/ui.md)). It's early: the run page, run lists and the log viewer come next.

```sh
kiln ui                       # opens the UI in a browser, already signed in
kiln ui --no-open             # prints the link instead: it works once, within a minute
```

Without the CLI, open the server's URL and paste the admin token. Either way the browser gets a session cookie (`HttpOnly`, `SameSite=Strict`, `Secure` when `KILN_PUBLIC_URL` is https); sessions end after 7 days unused, after 30 days, on sign-out, and when `KILN_ADMIN_TOKEN` changes ([rest-api.md](../design/rest-api.md), section 7). Behind a reverse proxy, keep `KILN_PUBLIC_URL` the address people open, and pass the `Origin` and `Sec-Fetch-*` headers through. The org can't be named after the server's own paths (`api`, `assets`, `git`, `login`, ...).

The image has the UI built in. A server built from source has it only with `just ui-build` and then `cargo build -p kiln-server --features ui`; without it, pages say so and the API works as before.

## Users and roles

People get org roles (`owner`, `member`, `viewer`) and project roles (`manage`, `run`, `read`); the admin token may do anything ([auth.md](../design/auth.md)). Sign-in through an identity provider isn't built yet, so for now the admin token creates users and grants roles:

```sh
API=localhost:8080/api/v1; AUTH="Authorization: Bearer $KILN_ADMIN_TOKEN"
curl -H "$AUTH" -X POST $API/users -d '{"name": "alice"}' -H 'content-type: application/json'
curl -H "$AUTH" -X PUT $API/orgs/default/members/<user id> -d '{"role": "member"}' -H 'content-type: application/json'
```

Members get the org's default project role, `run` unless changed (`PATCH /orgs/default` with `{"default_project_role": "read"}`). A project can be made **public**: anyone, signed in or not, may then read its runs, logs and files, but not trigger, cancel or see its settings and secrets:

```sh
curl -H "$AUTH" -X PATCH $API/orgs/default/projects/app -d '{"public": true}' -H 'content-type: application/json'
```

Changes are recorded in the org's audit log (`GET /orgs/default/audit`).

## REST API

The CLI uses the server's REST API, and scripts can too ([rest-api.md](../design/rest-api.md); the OpenAPI document is in `api/openapi.json` and at `/api/v1/openapi.json`):

```sh
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/runs
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1
curl -X POST -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1/cancel
```

## Licences

The server is under the GNU AGPL, version 3 only, and the `kiln` command line and `kiln-runner` under the Apache License 2.0 ([LICENSE](../LICENSE)). Running Kiln, modified or not, puts nothing under the AGPL but Kiln itself: your pipelines and the code they build are yours. If you modify the server and let people use it over a network, offer them your modified source (AGPL-3.0, section 13): point `SOURCE_REPOSITORY` in `crates/kiln-server/src/lib.rs` at it, and `GET /api/v1/server` and the server's startup log show it.

What the image ships, and where its licences are:

- **Kiln** (`kiln-server`, `kiln`, `kiln-runner`): `/usr/share/doc/kiln/` holds LICENSE, the licence texts, and `THIRD-PARTY-NOTICES.txt` with the licences of the Rust crates and Go modules compiled in, and of the npm packages in the web UI. The release archives of the CLI and the runner carry the same files.
- **The docker CLI** (Apache-2.0, from [docker/cli](https://github.com/docker/cli) at the tag in the Dockerfile): `/usr/share/doc/docker-cli/`.
- **Debian 13 packages** of the base image, [`gcr.io/distroless/cc-debian13`](https://github.com/GoogleContainerTools/distroless) (glibc, libgcc, ca-certificates, tzdata and the like; some under the GPL or LGPL): each one's licence is in `/usr/share/doc/<package>/copyright`, and its version in `/var/lib/dpkg/status.d/`. Their sources, at those versions, are on [sources.debian.org](https://sources.debian.org) and [snapshot.debian.org](https://snapshot.debian.org). There is no shell, package manager or git in the image.
