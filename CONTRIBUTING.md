# Contributing

Hod is written in Rust ([ADR-0007](design/adr/0007-rust.md)). Read [ARCHITECTURE.md](ARCHITECTURE.md) first, then the [design docs](design/) for the area you're changing.

## Contributor License Agreement

Contributions to Hod are under a contributor license agreement ([CLA.md](CLA.md), based on the Harmony agreements). You keep the copyright in your work. The agreement lets the project also offer Hod under other terms, such as a hosted service built on the AGPL server ([ADR-0011](design/adr/0011-multi-org.md#self-hosted-and-saas)), and promises that your contribution stays available under the licence it was submitted under (Apache-2.0, AGPL-3.0-only or, for the documentation, CC-BY-4.0, see [LICENSE](LICENSE)). It covers the whole repository.

- **Individuals:** on your first pull request, the CLA Assistant bot asks you to sign with one click. The signature covers all your later pull requests, and the bot's check must pass before a pull request is merged.
- **Companies:** if you contribute as part of your job, your employer signs the [entity agreement](CLA-entity.md) as well. Open an issue to ask the maintainer where to send it.
- **Code you didn't write:** say where it comes from and under which licence in the pull request ([CLA.md](CLA.md), section 7).
- Dependency bots (dependabot, renovate) are exempt.

## Setup

You need:

- **Rust**
- **Go 1.27+**, as a build tool only: it runs buf and builds the CEL checker module. buf and the protoc plugins are pinned in `tools/go.mod` and installed by `just tools`.
- **[just](https://github.com/casey/just)**
- **Docker**, for the tests and `hod local run`
- **Node 24+ and [pnpm](https://pnpm.io) 11+**, only for the web UI (`ui/`): `just ui-dev`, `just ui-check`, and server builds with `--features ui`. Rust work never needs them.
- **[prek](https://prek.j178.dev)** 0.5.11 or later, for the git hooks: `cargo binstall prek`, `mise use prek`, `brew install prek` or `cargo install --locked prek`

```sh
just hooks    # install the git hooks in prek.toml: file hygiene, secrets and rustfmt on commit, clippy on push
just          # list recipes
just check    # generated code up to date, lint, clippy, tests, build: run before committing
just install  # install the hod CLI into ~/.cargo/bin
```

`hod runner start` runs the `hod-runner` binary. From a source build, install it too with `cargo install --locked --path crates/hod-runner`, or let `hod runner start` download the build that matches your server.

`prek run --all-files` runs the commit hooks on every file. To skip one hook, set `SKIP`, as in `SKIP=cargo-clippy git push`.

The `gitleaks` hook refuses a commit that adds a secret: a private key, a cloud or forge token, a Hod token or a password in a URL (the rules are in `.gitleaks.toml`). Its first run downloads gitleaks with curl into `~/.cache/hod`. A test value that only looks like a secret gets `// gitleaks:allow` at the end of its line; use `SKIP=gitleaks` only when that can't be done. The pipeline's `secrets` job scans the tree too, and `just secrets` scans every commit.

To build without Go, run `just celcheck` on a machine that has Go, then `HOD_CELCHECK_WASM=target/celcheck.wasm cargo build`.

Hod builds itself: `hod local run` in this repository runs `.hod/pipeline.yaml`.

## Tests

- `just test` runs the tests under [cargo-nextest](https://nexte.st). It fails, rather than skips, when Docker or Postgres is missing. At most once a day it first runs `just sweep`, which deletes the oldest build files until `target/` holds at most 25 GB.
- Before building, it starts the test services (`dev/start-test-services.sh`): a registry the `docker: true` tests use as their mirror (`hod-test-registry`) and GitLab CE (`hod-test-gitlab`, about 2.5 GB of RAM; its first start takes minutes). Tests start the rest themselves: Postgres (`hod-test-postgres`, or `HOD_TEST_DATABASE_URL`), Forgejo (`hod-test-forgejo`) and Vault (`hod-test-vault`). All are kept between runs.
- What each kind of test may use, and why, is in [design/testing.md](design/testing.md), sections 3 and 4.
- Where Docker's bridge network doesn't work, `HOD_DOCKER_NETWORK=host` puts the tests' containers on the host network.
- The testing rules, including what snapshot tests mean, are in [design/testing.md](design/testing.md).

## Errors

- **Library crates** (`hod-store`, `hod-engine`, `hod-executor`, `hod-forge`, `hod-git`, the server's modules) return error types made with `thiserror`, not strings. A variant says what was being done, with its context in fields (`Dir { path, source }`), and the error it wraps is its `#[source]`.
- **`Display` says what this layer was doing, never its source.** The source is printed by whoever shows the error: `hod_api::Chain(&e)` prints `what: why: cause`, in logs (`tracing::warn!(error = %Chain(&e), ...)`) and in messages built from errors. `{e}` alone drops the causes. A wrapper that adds nothing is `#[error(transparent)]`.
- **The binaries** (`hod`, `hod-runner`) use `anyhow`: `.context("what")` instead of `map_err(|e| format!("what: {e}"))`, and print errors with `{e:#}`.
- **A kind only where a caller decides on it.** `hod_executor::ErrorKind` decides between reason codes `config` (the job's fault, not retried) and `setup` (the machine's); `StorageErrorKind` whether to retry. Don't add kinds nothing branches on.
- **HTTP clients come from `hod-tls`** (`hod_tls::http`, `blocking_http`, or `client()` where `reqwest::Client::new()` would do). reqwest is built without a TLS provider, so a client made any other way panics; clippy refuses `reqwest::Client::new`, `builder` and `reqwest::get` (`clippy.toml`).
- **Strings stay where they are the message itself:** a job's reason text, CEL and pipeline diagnostics, `aws-lc-rs`'s errors, config errors at startup. `just lint` (`.hod/no-string-errors.sh`) fails if a library crate gets more `Result<_, String>` or `map_err(|e| format!(...))` than it has; lower its number when you remove some.

## Database queries

The server keeps its state in Postgres ([ADR-0008](design/adr/0008-postgres.md)), through sqlx, which checks every query against the schema at compile time. Builds don't need a database: they read the committed `.sqlx/` cache. After changing a query or a migration:

```sh
just db             # start a dev Postgres
just sqlx-prepare   # refresh .sqlx/, and commit it with your change
```

`just check` fails if `.sqlx/` is out of date.

Until the first release (`0.0.1-alpha.1`), migrations may still be edited in place. From then on they only go forward: a released migration is never changed, there are no down migrations, and upgrading from any released version must work when versions are skipped (KIL-43, [ADR-0011](design/adr/0011-multi-org.md#self-hosted-and-saas)).

Migrations run while servers serve traffic, on tables that may hold millions of rows, so a migration must not lock a busy table for long. `just lint-migrations` (part of `just check`, and a pipeline job) runs [squawk](https://squawkhq.com) on them; its settings are in `.squawk.toml`. The rules:

- **Start with `SET LOCAL lock_timeout = '5s'`.** A migration waiting for a lock blocks every query behind it; better that it fails and the server restarts and tries again.
- **Add constraints `NOT VALID`, then `VALIDATE CONSTRAINT`** in the next migration. Adding one checks every row under a lock that blocks writes; validating checks them under one that doesn't. Postgres 18 can do this for `NOT NULL` too.
- **Create indexes `CONCURRENTLY`**, alone in a migration that starts with `-- no-transaction` (sqlx then runs it outside a transaction, which `CONCURRENTLY` needs).
- **New columns** are nullable or have a constant default: Postgres then adds them without rewriting the table.
- **Read the time from `hod_now()`**, in queries and in column defaults, never from `now()`: tests move it (design/testing.md, section 1).
- **No backfills** of whole tables in a migration: the server does them in batches, or the code copes with both shapes.
- **A new reason code** is an `INSERT INTO reason_codes`, with its `hod_api::ReasonCode` variant (a test compares them). If runners report it, it is also a `JobOutcome` value in `runner.proto`, mapped in `crates/hod-runner/src/job_process.rs` and `crates/hod-server/src/runners/messages.rs`.

## Dev environment

`just dev` starts:

- the dev Postgres;
- a [Forgejo](https://forgejo.org) on `localhost:3000` (`HOD_DEV_FORGEJO_PORT`), on the host network and listening on `127.0.0.1` only. `just dev` pushes `HEAD` to its `hod/hod` repository, with a webhook to the dev server, and writes `.dev/env` with tokens and URLs (`dev/forgejo.sh`).

Hod itself runs from cargo on this machine:

```sh
just dev-server     # the server, on localhost:8090
just dev-runner     # a runner that allows docker: true
just dev-push       # push HEAD: starts a run through the webhook, and the commit shows a status per job
just dev-trigger    # or start a run by hand
```

The web UI (`ui/`, Node and pnpm):

```sh
just ui-dev         # Vite on localhost:5173, forwarding /api to just dev-server; sign in with the token, or hod ui --no-open with the port changed to 5173
just ui-check       # lint, types, tests, licences, API types up to date
just ui-e2e         # Chromium against the server with the UI built in, on a fresh test database
just ui-types       # after just openapi
```

To remove it all:

```sh
docker rm -f hod-dev-forgejo hod-dev-postgres && docker volume rm hod-dev-forgejo && rm -r .dev
```

### GitHub in development

GitHub has to reach the dev server for webhooks, so they go through a relay:

1. Create a channel on [smee.io](https://smee.io). The relay sees the payloads, so use a throwaway repository.
2. Run `npx smee-client --url <channel> --target http://localhost:8090/api/v1/orgs/default/webhooks/github`.
3. Run `just dev-github-setup <channel>` (add `--github-org <org>` to register the App under an org). It registers a private GitHub App for the dev server, writes `.dev/github-app.pem` and `.dev/github-app.env`, and prints the link that installs it. `just dev-server` picks them up.

Pushes and pull requests on the repositories where the App is installed then start runs, and each job shows as a check run. When you're done, delete the App on GitHub (Settings → Developer settings → GitHub Apps) and run `rm .dev/github-app.*`.
