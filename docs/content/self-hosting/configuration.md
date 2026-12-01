---
title: Configuration
description: "The server's settings: environment variables and the TOML file."
---

# Configuration

The server reads environment variables, or a TOML file with `hod-server --config FILE` (or `HOD_CONFIG`); environment variables override the file.

| Variable | Default | |
|---|---|---|
| `DATABASE_URL` | (required) | Postgres 18+ ([Database](./database.md)) |
| `HOD_DATABASE_MAX_CONNECTIONS` | `16` | The connection pool's size |
| `HOD_DATABASE_STATEMENT_TIMEOUT` | `30s` | Postgres cancels a statement that runs longer |
| `HOD_DATABASE_LOCK_TIMEOUT` | `10s` | A statement fails if it waits longer for a lock |
| `HOD_ADMIN_TOKEN` | (required) | 32+ characters |
| `HOD_RUNNER_TOKEN` | | Bootstrap token runners register with; 32+ characters. Changing or unsetting it revokes the old one at the next start, and it follows `HOD_ORG` |
| `HOD_LISTEN` | `0.0.0.0:8080` | |
| `HOD_PUBLIC_URL` | | The URL forges and runners reach the server at |
| `HOD_STORAGE` | `file:///var/lib/hod/blobs` | Or `s3://bucket/prefix` |
| `HOD_ORG` | `default` | |
| `HOD_GIT_PROTOCOLS` | `https` | URL schemes the server may fetch repositories with; `http` and `file` only for trusted setups and tests. Hod speaks git itself (gitoxide) over `http` and `https`; `file` runs `git-upload-pack` and `ssh` runs `ssh`, which the image doesn't have |
| `HOD_CACHE_SCOPE_LIMIT` | `10G` | Size cap per cache scope |
| `HOD_CACHE_KEEP_DAYS` | `7` | Cache entries unused for this long are deleted |
| `HOD_JOB_FILES_LIMIT` | `10G` | Size cap on a job's `files:` archives, in all |
| `HOD_LOG_LIMIT` | `100M` | Size cap on a job attempt's log: past it the job fails with `log_limit`, keeping what it printed before |
| `HOD_JOB_TIMEOUT` | `6h` | How long a job without `timeout:` may run (a duration: `90m`, `1d12h`) |
| `HOD_MAX_JOB_TIMEOUT` | | The longest any job may run, whatever its `timeout:`; no cap by default |
| `HOD_SHUTDOWN_TIMEOUT` | `25s` | How long a stopping server waits for requests in flight ([Stopping](./upgrading.md#stopping)) |
| `HOD_TLS_CERT`, `HOD_TLS_KEY` | | PEM files to serve https; reloaded on SIGHUP ([TLS](./tls.md)) |
| `HOD_SECRETS_KEY_FILE` | | The key stored secrets are encrypted with; without it, none can be stored ([Secrets](./secrets.md)) |
| `HOD_SECRETS_OLD_KEY_FILES` | | Old keys, comma-separated, until `hod-server rotate-key` has moved off them |
| `HOD_RUNNER_DOWNLOADS` | `/usr/share/hod/runners` in the image | The `hod-runner` builds the server hands out ([Runners](./runners.md)) |
| `HOD_OIDC_ISSUER_URL` | `HOD_PUBLIC_URL` | Where clouds fetch the OIDC discovery document and JWKS ([OIDC identity](./oidc.md)) |
| `HOD_FORGEJO_*` | | [Forgejo](./forgejo.md) |
| `HOD_GITLAB_*` | | [GitLab](./gitlab.md) |
| `HOD_GITHUB_*` | | [GitHub](./github.md) |
| `HOD_AUTH_SERVER_ADMINS` | | Server admins by identity, comma-separated (`github:<id>`, `<provider>:<subject>`); sign-in providers are `[[auth.providers]]` in the file ([Users and roles](./users.md)) |
| `RUST_LOG` | `info` | Log level |
| `HOD_LOG_FORMAT` | | `json` for JSON logs |
