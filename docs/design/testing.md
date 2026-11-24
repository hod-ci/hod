# Testing

How Kiln is tested, and the rules tests follow. Some of this exists today; the rest is the plan, borrowed mostly from [uv](https://github.com/astral-sh/uv) (`crates/uv-test`, `.config/nextest.toml`, `scripts/publish/test_publish.py`, `test/ecosystem/`), which tests against many package registries while depending on few of them day to day. Kiln has the same problem with forges.

## 1. Rules

- **Tests never skip silently.** `just test` sets `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB`, so a test that needs Docker or Postgres fails when they are missing instead of passing as skipped.
- **Contracts have their own checks.** The REST API (`api/openapi.json`: `just openapi`, a test, and `oasdiff` in `just breaking`), the protos (`buf breaking`) and the sqlx query cache (`just sqlx-check`) are what clients depend on. A snapshot never stands in for these checks.
- **Snapshots record current behaviour, not a promise** (section 2).

## 2. Snapshot tests

Snapshot tests (`insta`) compare output with a stored copy, usually inline in the test. They suit output that people read: `kiln plan`, compiler diagnostics, CLI output, and later the forge webhook → `kiln.v1.Event` conversion.

Kiln is early, and its output will change: the pipeline format, diagnostics and CLI output are all expected to move after early users try them. So:

- **A snapshot is not a spec.** It records what the code prints today. When a change to the output is intended, update the snapshot (`cargo insta test --accept`, or `cargo insta review`), read the diff, and commit it with the change. Don't bend the code back to match an old snapshot.
- **A failing snapshot is a question, not a verdict:** was this change intended? If yes, accept it. If not, it caught a regression.
- **Read every accepted diff.** Accepting is one command, so a regression can hide in a large diff. Keep snapshot diffs small enough to read: one behaviour per test.
- **Assert what matters, snapshot how it looks.** That a pipeline fails to compile, at which line, or that a job is skipped, is an explicit assertion. The wording and layout of the message is a snapshot. A rewording then touches only snapshots; a change in behaviour breaks an assertion.
- **Filter what varies:** temp paths, IDs, timestamps, durations and hashes are replaced with placeholders such as `[TMP]` before comparing (uv's `TestContext` filters).
- **Don't snapshot large internal structures** (a full IR dump) that change often and that nobody reviews by eye.

## 3. Tiers

| Tier | What | Status |
|---|---|---|
| Unit and crate tests | Pure Rust, no services | Today |
| Local services | Docker (engine and executors), a throwaway Postgres container (`kiln-test-postgres`) | Today |
| Recorded payloads and fakes | Webhook payloads a real forge sent, in `crates/kiln-forge/tests/fixtures/<forge>/`, converted in kiln-forge's `recorded` test; `just record-forgejo-fixtures` records them again. A fake forge (`wiremock`) for the status client, and `kiln_server::testing::TestForge` (Forgejo's parsing over local `file://` repositories, statuses recorded) for the server's webhook tests | Today (Forgejo) |
| A real local forge | `kiln_server::testing::ForgejoServer`: Forgejo in a container on the host network, `kiln-test-forgejo` on port 54331, shared by tests and kept between runs (it takes 5 s or more to start). Each test gets its own users, `kiln-<id>` and `other-<id>`, deleted when it ends; `just record-forgejo-fixtures` uses a fresh container instead, so the recorded payloads keep `kiln` and `other`. The kiln crate's `forgejo` test pushes, opens pull requests, tags and forks, and checks runs and commit statuses end to end | Today |
| Real hosted forges | GitHub, GitLab.com, Bitbucket and Codeberg (Forgejo) test accounts; needs secrets, so it runs on the default branch or nightly, never for fork pull requests | Later |
| Ecosystem | Real repositories' CI ported to Kiln pipelines: `kiln plan` snapshotted, some run end to end | Later; doubles as a check of the pipeline format |

## 4. Running tests

`just test` runs the suite with [cargo-nextest](https://nexte.st/) (pinned, installed by `just tools`), then the doc tests, which nextest doesn't run. `.config/nextest.toml` reports tests slower than 60 s and kills any test still running after 10 minutes, so a deadlock in a long poll or a lease can't hang the suite. Tests that must run alone go in the `serial` test group, and the `ci` profile (`--profile ci`) writes JUnit to `target/nextest/ci/junit.xml`. Arguments narrow a run down: `just test -E 'test(runner)'`.

Each crate's integration tests are one test binary, `tests/it/main.rs` with a module per area (as in uv), because every test binary links the crate's whole dependency tree. Add a module there rather than a new file in `tests/`. Debug builds keep only line tables (`[profile.dev]` in `Cargo.toml`), so binaries stay small; set `CARGO_PROFILE_DEV_DEBUG=true` for a session in a debugger.

Snapshot tests use [insta](https://insta.rs) with inline snapshots. When output changes, `just snapshots` runs the tests and opens `cargo insta review` (pinned, installed by `just tools`) to accept or reject each change after reading it.

## 5. Not yet

- One `TestContext` for integration tests: server, database, forge and CLI, with `with_*` builders and the snapshot filters.
- An injectable clock, so tests of leases and schedules don't sleep.
