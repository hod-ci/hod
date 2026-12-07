# Testing

How Hod is tested, and the rules tests follow. Borrowed mostly from [uv](https://github.com/astral-sh/uv) (`crates/uv-test`, `.config/nextest.toml`, its CI's `plan` job), which tests against many package registries, as Hod does against forges. The research, and how cargo, nextest, Woodpecker, python-gitlab and Buildkite do it, is in [design/research/testing.md](research/testing.md). Parts marked *(planned)* are being built in the testing overhaul (2026-11-25).

## 1. Rules

- **Tests never skip silently.** `just test` sets `HOD_REQUIRE_DOCKER` and `HOD_REQUIRE_DB`, so a test that needs Docker, Postgres or a forge container fails when it is missing instead of passing as skipped.
- **No retries.** No nextest profile retries a test (uv doesn't either). A test that fails and passes on a rerun has a bug, in the test or in Hod, and is fixed rather than retried. Flakes are hunted by a nightly stress run (section 6), not discovered in pull requests.
- **Time is injected, not waited for.** The server's deadlines (leases, long polls, webhook and status retries, backoff, schedules, timeouts) run on one `hod_store::Clock`. In Postgres, every query and column default reads the time from `hod_now()`, never `now()` (a test in hod-store checks this): it is `now()` plus the `hod.now_offset` setting, which only a test clock sets, on each connection the store hands out. In Rust the server reads `app.clock.now()` and sleeps on `app.clock`. A test moves the clock forward (`TestServer::advance`, or `Clock::advance` on a store from `database_with_clock`): Rust and Postgres both see the jump, and loops sleeping on the clock wake up. Real time keeps passing, so a real `hod-runner` in another process still works against a server whose clock jumped. Times compared with another process's clock stay on real time: runner assertions, credential expiry, blob URL expiry. Tests wait on events (a log line, a status, a reply), never on a fixed sleep, and assert no durations.
- **Contracts have their own checks.** The REST API (`api/openapi.json`: `just openapi`, a test, and `oasdiff` in `just breaking`), the protos (`buf breaking`) and the sqlx query cache (`just sqlx-check`) are what clients depend on. A snapshot never stands in for these checks.
- **Snapshots record current behaviour, not a promise** (section 2).

## 2. Snapshot tests

Snapshot tests (`insta`) compare output with a stored copy, usually inline in the test. They suit output that people read: `hod plan`, compiler diagnostics, CLI output, and later the forge webhook → `hod.v1.Event` conversion.

Hod is early, and its output will change: the pipeline format, diagnostics and CLI output are all expected to move after early users try them. So:

- **A snapshot is not a spec.** It records what the code prints today. When a change to the output is intended, update the snapshot (`cargo insta test --accept`, or `cargo insta review`), read the diff, and commit it with the change. Don't bend the code back to match an old snapshot.
- **A failing snapshot is a question, not a verdict:** was this change intended? If yes, accept it. If not, it caught a regression.
- **Read every accepted diff.** Accepting is one command, so a regression can hide in a large diff. Keep snapshot diffs small enough to read: one behaviour per test.
- **Assert what matters, snapshot how it looks.** That a pipeline fails to compile, at which line, or that a job is skipped, is an explicit assertion. The wording and layout of the message is a snapshot. A rewording then touches only snapshots; a change in behaviour breaks an assertion.
- **Filter what varies:** temp paths, IDs, timestamps, durations and hashes are replaced with placeholders such as `[TMP]` before comparing (uv's `TestContext` filters).
- **Don't snapshot large internal structures** (a full IR dump) that change often and that nobody reviews by eye.

## 3. Tiers

Every tier runs in every `just test` and in every run of Hod's pipeline, apart from the nightly jobs in section 6.

| Tier | What |
|---|---|
| Unit and crate tests | Pure Rust, no services |
| Property tests | `proptest` (`tests/it/props.rs` in a crate, `cron_props.rs` in hod-server) on code with invariants: secret masking (a secret never shows, however it is surrounded, repeated or overlapped; masking is idempotent), tag semver (round trips, never panics), the pipeline compiler (never panics on any text or odd values; valid pipelines compile the same way in any job order), schedule fire times (move forward and agree with `latest_at_or_before` across DST zones, Lord Howe's half hour included), and every forge's webhook parsing (never panics on generated JSON or mangled real payloads). 256 cases a property in `just test` (48 for the compiler), `PROPTEST_CASES` at night. A failure's seed lands in `proptest-regressions/` and is committed |
| Local services | Docker (engine and executors), a throwaway Postgres container (`hod-test-postgres`) |
| Recorded payloads and fakes | Webhook payloads a real forge sent, in `crates/hod-forge/tests/fixtures/<forge>/`, converted in hod-forge's `recorded` test; `just record-<forge>-fixtures` records them again. GitHub's come from octokit's webhook examples. A fake forge (`wiremock`) for each status client, and `hod_server::testing::TestForge` (a forge's parsing over local `file://` repositories, statuses recorded) for the server's webhook tests |
| Real local forges | Forgejo and GitLab in containers on the host network, shared by tests and kept between runs: `hod_server::testing::ForgejoServer` (`hod-test-forgejo`, port 54331) and `GitLabServer` (`hod-test-gitlab`, port 54332, GitLab CE 19.6 with its settings in `dev/start-test-services.sh`). Each test gets its own users and repositories, deleted when it ends. The hod crate's `forgejo` and `gitlab` tests push, open pull and merge requests, tag and fork, and check runs and commit statuses end to end. `just record-<forge>-fixtures` uses a fresh container, so recorded payloads keep stable names |
| A real Vault | `hod_server::testing::VaultServer` (`hod-test-vault`, port 54337, `hashicorp/vault` in dev mode on the host network), shared and kept like the forges, with a JWT auth mount per test that trusts the test server's OIDC issuer through its discovery document. The hod crate's `a_step_logs_in_to_vault_with_its_oidc_token` runs a job whose step logs in with its identity token, as a deploy would (secrets.md, phase S6) |
| A real S3-compatible store | `hod_server::testing::Garage` (`hod-test-garage`, port 31348 and 31349 for its RPC, below the ephemeral port range so nothing the tests start takes them first, `dxflrs/garage` as one node with one bucket and key on the host network), shared and kept, each test under a key prefix of its own (`TestOptions.storage: TestStorage::Garage`). Garage checks the `x-amz-checksum-sha256` an upload URL is signed with, as S3 does: `s3_upload_urls_take_only_the_content_they_were_signed_for` and the hod crate's `files_go_between_jobs_through_s3_storage`, a real runner on `s3://` storage |
| Ecosystem *(later, KIL-85)* | Real repositories' CI ported to Hod pipelines (design/research/ci-migration): `hod plan` snapshotted. It doubles as a check of the pipeline format |
| Real hosted forges | GitHub (checked by hand on github.com, phase 9). Test accounts on hosted forges need secrets, so they would run on the default branch only, never for fork pull requests. Later |

**Pulls inside job daemons.** Each `docker: true` job's daemon starts with no images, and pulling the same ones from Docker Hub for every test ran into its rate limit (429). `dev/start-test-services.sh` keeps a local registry, `hod-test-registry`, filled from this machine's own images (`images=` in the script: add any image a test pulls inside a job's daemon), and builds `hod-test-dind`, a daemon image that uses it as its mirror. `just test` sets `HOD_DIND_IMAGE` to it, which `hod_executor::Docker::new()` and `--dind-image` read. Registry mirrors for every runner are KIL-84.

GitLab takes minutes to start, so it must never be on the critical path. `just test` starts the test services (`dev/start-test-services.sh`: the test registry and GitLab) before cargo builds anything, so they boot while the tests compile, and the harness only waits for them. Hod's own `test` job does the same as its first command.

## 4. Running tests

`just test` runs the suite with [cargo-nextest](https://nexte.st/) (pinned, installed by `just tools`), then the doc tests, which nextest doesn't run. `.config/nextest.toml` reports tests slower than 60 s and kills any test still running after 10 minutes, so a deadlock in a long poll or a lease can't hang the suite. Tests that must run alone go in the `serial` test group. The `ci` profile (`--profile ci`) writes JUnit to `target/nextest/ci/junit.xml`; its per-test times are how the suite's speed is measured. Arguments narrow a run down: `just test -E 'test(runner)'`.

Each crate's integration tests are one test binary, `tests/it/main.rs` with a module per area (as in uv), because every test binary links the crate's whole dependency tree. Add a module there rather than a new file in `tests/`. A test binary can only name its own crate's binaries, so the hod crate's end-to-end tests run runners as `hod runner start` with the `hod-runner` beside the `hod` binary (`HOD_RUNNER_BIN`): nextest builds `hod-runner` before the hod crate's tests (a setup script in `.config/nextest.toml`), so `cargo nextest run -p hod` never runs an old one; plain `cargo test -p hod` needs `cargo build -p hod-runner` first. Debug builds keep only line tables (`[profile.dev]` in `Cargo.toml`), so binaries stay small; set `CARGO_PROFILE_DEV_DEBUG=true` for a session in a debugger.

Snapshot tests use [insta](https://insta.rs) with inline snapshots. When output changes, `just snapshots` runs the tests and opens `cargo insta review` (pinned, installed by `just tools`) to accept or reject each change after reading it.

**The test Postgres** runs with `fsync`, `synchronous_commit` and `full_page_writes` off: a test database never needs to survive a crash. Its data stays on disk, not on a tmpfs, since a run's databases add up to gigabytes of RAM. Each test's database is a copy of a template migrated once per set of migrations (`CREATE DATABASE … TEMPLATE`), not migrated again for every test. A test process holds an advisory lock for each database it makes, on a connection that lives as long as the process, and pruning drops every test database whose lock is free: its process has exited, passed or failed. nextest runs each test in its own process, so a database is dropped soon after its test ends. This matters under cargo-mutants, which runs the suite once per mutant: at about 10 MB a database, a 30-minute age limit left tens of gigabytes per shard. Databases named by older code, which hold no lock, are still dropped after 30 minutes. Only one process at a time prunes (an advisory lock) and manages the container (a file lock). The container's settings are versioned in its `sh.hod.test.config` label, and a container from older code is replaced.

**`TestContext`** (`hod_server::testing::test_context!()`) is how a new integration test sets up what it needs; existing tests move to it as they are touched. It owns a sandbox directory, and its builders start a test server (`with_server`) or join the shared Forgejo (`with_forgejo`). `command()` runs a program in the sandbox with its own `HOME`, XDG and Hod config directories, no global git config, a git ceiling at the sandbox, 100 columns and no colour, and without the variables that point Hod at a server. `filter()` replaces what varies for snapshots: the sandbox path (`[TMP]`), the servers' URLs (`[SERVER]`, `[FORGEJO]`), UUIDs (`[ID]`), commit SHAs (`[SHA]`), times (`[TIME]`) and durations (`[DURATION]`). The hod crate's `hod_cmd()` sandboxes the CLI the same way, and its tests' scratch paths come from `crate::tmp(name)`. Every sandbox is `target/tmp/run-<nextest run>/<test>`, so two runs from one tree, or two tests, never share a path, and directories of runs older than a day are removed.

## 5. Speed

The budget, measured from `--profile ci` JUnit: the whole suite well under 30 s of wall time on a 12-core machine, the forge containers aside, and no test over 15 s other than the GitLab and Docker-in-Docker ones. What keeps it there:
- one test binary per crate, line-table debug info (section 4);
- injected time instead of waits (section 1);
- template databases and a non-durable test Postgres (section 4);
- containers kept between runs and started before the build (section 3);
- end-to-end tests (containers, real runners, a real forge) in the `e2e` test group (`.config/nextest.toml`) with a high nextest `priority`, and the half-dozen longest higher still, so they start first and none is left as the run's tail. The group runs at most one test per CPU: more starved each other of the machine and broke on timing, and a lower cap (8) made the run slower, not steadier;
- long end-to-end scenarios split into tests that run in parallel, such as Forgejo's pushes and pull requests.

On pull requests, Hod's pipeline runs only the tests of the crates a change touches and of the crates that depend on them: `.hod/test-filter.sh` turns the diff against the base branch into a nextest filterset such as `rdeps(hod-forge)`. Docs, Markdown and `fuzz/` change no test. Anything else outside `crates/` (`Cargo.toml`, `Cargo.lock`, `.cargo/`, `.config/`, protos, `api/`, `.hod/`, `dev/`) runs everything, as do pushes to main and the nightly run. The filtered run is a step of its own (`if: has(event.pull_request)`), so its cached result never stands in for a full run of the same inputs.

## 6. Nightly

A server-side schedule named `nightly` (ADR-0017) runs Hod's pipeline every night. These jobs run only then (`if: event.type == "schedule" && event.name == "nightly"`); the ones marked *(planned)* aren't in `.hod/pipeline.yaml` yet:

| Job | What |
|---|---|
| stress | `cargo nextest run --stress-count 20 -E 'group(e2e)'`: any failure is a flake to fix (section 1) |
| fuzz | `cargo-fuzz` (`fuzz/`, outside the workspace, on a pinned nightly: `.hod/fuzz.sh`, `just fuzz [seconds] [targets]`), 10 minutes per target: `webhook_parse` (every forge), `webhook_verify` (GitLab's and Forgejo's signatures: random headers are never accepted), `pipeline_compile` (without the address sanitizer, which slows CEL's WebAssembly checker to one input a second), `mask` (a secret never shows) and `proto_decode` (runner messages, stored IR and events). Seeds in `fuzz/seeds/` come from the recorded payloads and Hod's pipelines; the growing corpus is kept in the job's cache. A crash's input is kept as a job file and becomes an ordinary regression test |
| mutants | `cargo-mutants` (`.cargo/mutants.toml`, `.hod/mutants.sh`, `just mutants [base]`) over the workspace in four shards (a matrix), the reports (`mutants.out/`, `missed.txt` lists the mutants no test caught) kept as job files. Each mutant runs its package's tests through nextest without the e2e group; generated code, test helpers and the CLI aren't mutated. Pull requests get the same over their diff (`--in-diff`). Both are advice (`allow_failure` on exit codes 2 and 3): a missed or timed-out mutant is a question for review, but a tree that doesn't build unmutated (exit 4) fails the job, since then nothing was tested. Copies of the tree go under `target/`, since `/tmp` may be RAM |
| coverage | `cargo llvm-cov nextest` (line and region coverage; branch coverage needs nightly), lcov and HTML as job files, without the generated protobuf code. Also on main, and `just coverage` here (`target/coverage/html/index.html`). A report, not a gate. On 2026-11-25: 88% of the lines over the workspace, from 76% (the hod CLI) to 95% (the pipeline compiler) |
| cold *(planned)* | the full suite with an empty cache, and property tests with more cases |
