---
title: Configuration
description: "The server's settings: environment variables and the TOML file."
---

# Configuration

The server reads environment variables, or a TOML file with `kiln-server --config FILE` (or `KILN_CONFIG`); environment variables override the file.

| Variable | Default | |
|---|---|---|
| `DATABASE_URL` | (required) | Postgres 18+ ([Database](./database.md)) |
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
| `KILN_SHUTDOWN_TIMEOUT` | `25s` | How long a stopping server waits for requests in flight ([Stopping](./upgrading.md#stopping)) |
| `KILN_TLS_CERT`, `KILN_TLS_KEY` | | PEM files to serve https; reloaded on SIGHUP ([TLS](./tls.md)) |
| `KILN_SECRETS_KEY_FILE` | | The key stored secrets are encrypted with; without it, none can be stored ([Secrets](./secrets.md)) |
| `KILN_SECRETS_OLD_KEY_FILES` | | Old keys, comma-separated, until `kiln-server rotate-key` has moved off them |
| `KILN_RUNNER_DOWNLOADS` | `/usr/share/kiln/runners` in the image | The `kiln-runner` builds the server hands out ([Runners](./runners.md)) |
| `KILN_OIDC_ISSUER_URL` | `KILN_PUBLIC_URL` | Where clouds fetch the OIDC discovery document and JWKS ([OIDC identity](./oidc.md)) |
| `KILN_FORGEJO_*` | | [Forgejo](./forgejo.md) |
| `KILN_GITLAB_*` | | [GitLab](./gitlab.md) |
| `KILN_GITHUB_*` | | [GitHub](./github.md) |
| `KILN_AUTH_SERVER_ADMINS` | | Server admins by identity, comma-separated (`github:<id>`, `<provider>:<subject>`); sign-in providers are `[[auth.providers]]` in the file ([Users and roles](./users.md)) |
| `RUST_LOG` | `info` | Log level |
| `KILN_LOG_FORMAT` | | `json` for JSON logs |
