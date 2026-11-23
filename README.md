# Kiln

Self-hosted, open-source CI/CD that feels like Linear, configures like Terraform, runs like Buildkite, and comes with an AI agent that understands your pipelines.

> **Status:** early development, private. "Kiln" is a working name.

## Try it

`kiln run` runs Kiln pipelines on your machine, in Docker. To try the pipeline format on a project of yours, install `kiln` on Linux (x86_64 or arm64) with the GitHub CLI logged in:

```
gh release download -R itayporezky/kiln -p install.sh -O - | sh
```

Then follow [docs/getting-started.md](docs/getting-started.md): a first `.kiln/pipeline.yaml`, `kiln validate`, `plan` and `run`, and how GitHub Actions workflows map to Kiln. Tell us what was hard to express with the "Pipeline format" issue template.

## Develop

Kiln is written in Rust ([ADR-0007](docs/adr/0007-rust.md)). Needs Rust, Go 1.27+ (a build tool only: it runs buf and builds the CEL checker module) and [just](https://github.com/casey/just). buf and the protoc plugins are pinned (`tools/go.mod`, `just tools`).

```
just          # list recipes
just check    # generated code up to date, lint, clippy, tests, build; run before committing
just install  # install the kiln CLI into ~/.cargo/bin
```

**Dev environment.** `just dev` starts the dev Postgres and a [Forgejo](https://forgejo.org) on `localhost:3000` (`KILN_DEV_FORGEJO_PORT`, host network), pushes `HEAD` to its `kiln/kiln` repository with a webhook to the dev server, and writes `.dev/env` with tokens and URLs (`dev/forgejo.sh`). Kiln itself runs from cargo on this machine: `just dev-server` serves on `localhost:8090`, `just dev-runner` runs a runner that allows `docker: true`, and `just dev-push` pushes `HEAD`, which starts a run through the webhook; the commit then shows a status per job. `just dev-trigger` starts a run by hand instead. Kiln's repository stays on this machine; the forge listens on `127.0.0.1` only. Remove it all with `docker rm -f kiln-dev-forgejo kiln-dev-postgres && docker volume rm kiln-dev-forgejo && rm -r .dev`.

**GitHub in development.** GitHub must reach the dev server for webhooks, so they go through a relay: create a channel on [smee.io](https://smee.io) (it sees the payloads, so use a throwaway repository) and run `npx smee-client --url <channel> --target http://localhost:8090/api/v1/orgs/default/webhooks/github`. Then `just dev-github-setup <channel>` registers a private GitHub App for the dev server (add `--github-org <org>` to register it under an org), writes `.dev/github-app.pem` and `.dev/github-app.env`, and prints the link that installs it; `just dev-server` picks them up. Pushes and pull requests on the repositories it is installed on then run, and each job shows as a check run. Delete the App on GitHub (Settings → Developer settings → GitHub Apps) and `rm .dev/github-app.*` when done.

Building without Go: `just celcheck` on a machine with Go, then `KILN_CELCHECK_WASM=target/celcheck.wasm cargo build`.

The server keeps its state in Postgres ([ADR-0008](docs/adr/0008-postgres.md)). Builds don't need a database: sqlx checks queries against the committed `.sqlx/` cache. After changing a query or migration, `just db` starts a dev Postgres and `just sqlx-prepare` refreshes the cache. Tests that need Postgres start a `kiln-test-postgres` container, or use `KILN_TEST_DATABASE_URL`. `just test` fails rather than skips when Docker or Postgres is missing; the testing rules, including what snapshot tests mean, are in [docs/design/testing.md](docs/design/testing.md). Where Docker's bridge network doesn't work, `KILN_DOCKER_NETWORK=host` makes both use the host network.

## Run the server

```
cp .env.example .env          # set KILN_ADMIN_TOKEN and KILN_RUNNER_TOKEN (openssl rand -hex 32)
docker compose up --build     # Kiln, a runner and Postgres
curl localhost:8080/readyz    # ok

export KILN_TOKEN=<the admin token>
kiln trigger --repo https://github.com/acme/app --sha <full SHA> [--ref main]
kiln runs                     # recent runs
kiln logs app#1 -f            # follow a run's job logs until it ends
kiln cancel app#1
kiln rerun app#1              # rerun its failed jobs as attempt 2 (--all: every job)
kiln deliveries               # webhook deliveries, and the run (or reason) of each
```

`kiln trigger` asks the server for a manual run: it fetches `.kiln/pipeline.yaml` at that commit, compiles it, and stores the run with its jobs. Jobs with nothing to wait for are queued; the rest wait for the jobs they need. `KILN_SERVER` (default `http://localhost:8080`) points the CLI elsewhere.

**Runners** run the jobs. The compose runner starts job containers on this machine's Docker through its socket, and keeps workspaces in `/var/lib/kiln-runner`. More runners can run anywhere that reaches the server: `KILN_RUNNER_TOKEN=<token> kiln runner --server https://ci.example.com` (`--labels`, `--slots`, `--network host`; see `kiln runner --help`). Create registration tokens with `kiln runner-tokens create [--pool P] [--one-time] [--expires-in 7d]`. `kiln runner --ephemeral` takes one job and exits, keeping its key in memory: with a one-time token, no long-lived secret stays on the machine, as an autoscaler's runners want. A runner registers once and keeps its identity, an Ed25519 key, in `--state-dir` (`~/.local/state/kiln/runner`), so it needs the registration token only the first time ([ADR-0013](docs/adr/0013-runner-identity-and-job-tokens.md)); `kiln` lists runners with the API (`GET /api/v1/orgs/{org}/runners`) and an admin removes one with `DELETE /api/v1/orgs/{org}/runners/{id}`. Jobs with `docker: true` get a Docker daemon of their own in a privileged container, and only run on runners started with `--allow-docker` ([ADR-0012](docs/adr/0012-docker-in-jobs.md)); the compose runner allows it. A runner calls the server and needs no open port. A job a runner loses (it crashes, or loses the network) goes back to the queue once its lease expires (about a minute), up to three attempts.

The CLI uses the server's REST API, which scripts can call too ([docs/design/rest-api.md](docs/design/rest-api.md); the OpenAPI document is in `api/openapi.json` and at `/api/v1/openapi.json`):

```
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/runs
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1
curl -X POST -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1/cancel
```

The project is created on the first trigger for a repository URL, and the ref defaults to the repository's default branch.

**Forgejo** (or Gitea) can start runs on every push and pull request and show a status per job on the commit ([docs/design/forges.md](docs/design/forges.md)). Set `KILN_FORGEJO_URL`, `KILN_FORGEJO_TOKEN` (an API token that may write commit statuses) and `KILN_FORGEJO_WEBHOOK_SECRET` (32+ characters), then add a webhook to the repository: URL `<KILN_PUBLIC_URL>/api/v1/orgs/default/webhooks/forgejo`, content type JSON, that secret, push and pull request events. The pipeline's `on:` decides which events run; `kiln deliveries` shows what each webhook did, and why one started no run. Repositories may be private: the server reads them with its token, and runners clone through the server, so the token never leaves it ([ADR-0014](docs/adr/0014-git-through-the-server.md)). Pull requests from forks don't run yet.

The server is configured with environment variables or a TOML file (`kiln-server --config FILE`): `DATABASE_URL` (required), `KILN_ADMIN_TOKEN` (required, 32+ characters), `KILN_RUNNER_TOKEN` (32+ characters; runners register with it), `KILN_LISTEN` (`0.0.0.0:8080`), `KILN_PUBLIC_URL`, `KILN_STORAGE` (`file:///var/lib/kiln/blobs` or `s3://bucket/prefix`), `KILN_ORG` (`default`), `KILN_GIT_PROTOCOLS` (URL schemes it may fetch repositories with: `https`; `http` and `file` only for trusted setups and tests) and the `KILN_FORGEJO_*` settings above, and `KILN_TLS_CERT` and `KILN_TLS_KEY` (PEM files) to serve https itself; it reloads them on SIGHUP. Without them it serves plain http, for a reverse proxy in front. `RUST_LOG` sets the log level and `KILN_LOG_FORMAT=json` logs JSON.

**TLS.** `kiln` and `kiln runner` refuse plain `http://` to another machine, so tokens never cross a network in the clear: use https, or `--insecure-http` (`KILN_INSECURE_HTTP`) on a network you trust, as the Compose file does on its own network. `--ca-cert FILE` (`KILN_CA_CERT`) trusts a CA besides the system's, for a server with an internal certificate; the runner passes it on to git, and to steps that push.

## Use

The CLI compiles a pipeline, type-checks every CEL expression, shows what a run would do for an event, and runs it on your machine. It finds `.kiln/pipeline.yaml` in the current directory or the repository root; `--file` picks another.

```
kiln run                                        # run the pipeline for a push to the current branch, in Docker
kiln run --job test                             # only test and the jobs it needs
kiln run --no-cache                             # run every step, ignoring the step cache
kiln validate                                   # report every problem with file:line:col
kiln plan                                       # push to the current branch
kiln plan --event pull_request --base master    # changed files from git diff master...HEAD
kiln plan --event tag --ref v1.2.0
kiln plan --event manual --ref main            # as kiln trigger would run it
kiln plan --event-file event.json               # a kiln.v1.Event in proto JSON
kiln compile                                    # the compiled IR as JSON
```

v0 supports `on` (push, pull_request; manual runs from `kiln trigger` are always allowed), `vars`, and jobs with `needs`, `runs-on`, `image`, `env`, `if` and steps (`run`, `dir`, `env`, `if`, `cache.inputs`, `outputs`). Other keys from the design are rejected with "not supported in v0 yet".

`kiln run` needs Docker. Each job runs in a fresh container with a copy of your working tree (uncommitted changes included, ignored files left out); only declared `outputs` pass between jobs, and steps with `cache.inputs` are skipped when nothing they depend on changed. Logs are kept in `~/.cache/kiln/runs/`. Kiln builds itself this way: `kiln run` in this repository runs `.kiln/pipeline.yaml` (buf lint, the CEL checker module, rustfmt, clippy, tests and a release build) in about four minutes. The rules are in [docs/design/execution.md](docs/design/execution.md). If containers can't reach the internet on Docker's default network, try `--network host`.

The first run compiles the embedded CEL checker (about 2 s) and caches it in `~/.cache/kiln` (`$KILN_CACHE_DIR` overrides); later runs take a few milliseconds.

## Docs

| Doc | What's in it |
|---|---|
| [VISION.md](VISION.md) | Why Kiln exists, who it's for, principles, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System overview: server, runners, CLI, IR, caching, security |
| [docs/design/](docs/design/) | Detailed designs per area, starting with the [pipeline format](docs/design/pipeline-format.md), [execution](docs/design/execution.md) and [scheduling](docs/design/scheduling.md) |
| [docs/adr/](docs/adr/) | Numbered decision records |
| [docs/research/](docs/research/) | Prior art: how other CI systems are built |
| [docs/examples/](docs/examples/) | Example Kiln pipelines next to their GitHub Actions equivalents |

## License

The `kiln` command line (including `kiln run` and `kiln runner`) and the crates it is built from are licensed under [Apache-2.0](LICENSES/Apache-2.0.txt). The server (`kiln-server`, `kiln-store`, `kiln-forge`) is licensed under [AGPL-3.0-only](LICENSES/AGPL-3.0-only.txt). [LICENSE](LICENSE) lists which is which.
