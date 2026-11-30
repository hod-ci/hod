# Walking skeleton (milestone 1): phases

Tracks the work for milestone 1 (ARCHITECTURE.md, Milestones): Kiln builds itself on its own server on every push. A push to Kiln's repository on a local Forgejo starts a run on `kiln-server`, `kiln runner` executes its jobs, `kiln logs -f` follows them, the result goes back to Forgejo as a commit status, and unchanged steps come from the server's step cache. One org, one admin token, Postgres (via Compose) and local disk. No web UI.

Decisions this builds on: [ADR-0008](../adr/0008-postgres.md) (Postgres), [ADR-0009](../adr/0009-blob-storage.md) (blob storage), [ADR-0010](../adr/0010-sync-engine-async-edges.md) (sync engine, async edges), [ADR-0011](../adr/0011-multi-org.md) (multi-org), [runner-protocol.md](runner-protocol.md) and [testing.md](testing.md).

Each phase ends with something that runs. After every phase, `kiln local run` on Kiln's own pipeline must still pass, and `just test` (which can't skip Docker or Postgres tests) must pass.

Order (revised 2026-11-19): the shortest path to something useful comes first. Runners run jobs (4), then Kiln builds itself on every push through a forge (5), then the server's step cache (6), the first server feature that sets Kiln apart. Hardening (7) and the production-grade log hub (8) come after, and may move to milestone 2. Every CI system has leases and requeueing; nobody picks Kiln for them, so they are built well enough to be correct first and tested in depth later.

## Phase 1: Engine ready for the runner (no server)
- [x] Engine entry point that runs **one job** from an assignment (IR, event, job name, needed jobs' results and outputs).
- [x] Storage trait for step-cache entries and outputs. The local implementation is today's disk store.
- [x] `kiln local run` rebuilt on the one-job entry point and the storage trait, with its behaviour unchanged.
- [x] Supervisor ↔ job pipe protocol: length-prefixed protobuf in an internal proto package (not `kiln.v1`).
- [x] `kiln runner job`: runs one job in a child process, sends events over the pipe, and asks the supervisor for cache and blob operations. SIGTERM cancels the job.

**Demo:** a test supervisor sends an assignment and receives the job's events over the pipe. Done 2026-11-19: `crates/kiln/tests/it/runner_job.rs`.

## Phase 2: `kiln-store` and an empty `kiln-server`
- [x] Design doc `server-state.md`: tables, the state machines they hold (Run, Job, Step, Runner, lease), and the transactions that move them.
- [x] `kiln-store`:
  - [x] sqlx and migrations: orgs, projects, runs, jobs (with their leases), steps, job outputs, runners, registration tokens, cache entries, server keys;
  - [x] `org_id` a required argument of every query function.
- [x] Postgres is external (ADR-0008): `kiln-server` needs `DATABASE_URL`. Tests use a throwaway `postgres` container or `KILN_TEST_DATABASE_URL`; `just db` starts a dev database.
- [x] Compile-time checked queries with the sqlx offline cache committed (`just sqlx-prepare`, `just sqlx-check`).
- [x] `kiln-server` binary:
  - [x] configuration in TOML plus environment variables;
  - [x] tokio and a Connect server;
  - [x] admin token (constant-time comparison, never logged);
  - [x] health endpoint;
  - [x] `tracing` from the start.
- [x] Blob storage through `object_store`: local disk with server-signed URLs and a `/blobs/…` endpoint; S3 configurable.
- [x] Creates one org at startup.
- [x] `Dockerfile` (non-root) and `compose.yaml` (Kiln + `postgres:18`), with a quick start in the README.

**Demo:** `docker compose up` starts Kiln and Postgres; the server creates its org, answers `/readyz`, and stores and serves a blob through a signed URL. Done 2026-11-19: `compose.yaml`, and `crates/kiln-server/tests/it/server.rs` for blobs.

## Phase 3: Trigger and plan
- [x] Design the public API: REST and JSON ([rest-api.md](rest-api.md), `api/openapi.json`), to trigger, get, list and cancel runs and to read a job's log from a byte offset (polled by `kiln logs -f` at first; Phase 8 added streaming). First built as Connect RPCs, then moved to REST before Phase 4.
- [x] The server fetches `.kiln/pipeline.yaml` at the commit with a shallow fetch (`git fetch` at first, gitoxide since KIL-89), compiles it in `spawn_blocking`, and stores the Run with its IR snapshot and its Jobs.
- [x] Scheduler (no background loop: it runs inside every transaction that changes a job, server-state.md §4):
  - [x] queues jobs whose `needs` are done;
  - [x] evaluates job-level `if:`;
  - [x] derives the Run's status from its Jobs.
- [x] `kiln trigger --repo URL --sha SHA` (with the admin token).

Decisions made along the way: a new `manual` event type, always allowed for now (`on.manual` and inputs come with scheduling.md); the project is created on the first trigger for a repository URL; the ref defaults to the remote's default branch; the server fetched with `git`, fenced in by `GIT_ALLOW_PROTOCOL` and `KILN_GIT_PROTOCOLS` (since KIL-89 it uses gitoxide through `kiln-git`, with no git binary, fenced in by `KILN_GIT_PROTOCOLS`).

**Demo:** `kiln trigger` creates a run whose first jobs wait in the queue. Done 2026-11-19: `crates/kiln/tests/it/trigger.rs` triggers Kiln's own pipeline (`celcheck` and `protos` queued, the rest pending); `crates/kiln-server/tests/it/advance.rs` drives runs to their end.

## Phase 4: Runners run jobs, and you can watch them
The fastest path to Kiln running its own pipeline on its own server, with the minimum needed to watch and stop a run. Cut down on 2026-11-19: the step cache, credential rotation, ephemeral runners and job tokens moved to phases 6 and 7.

- [x] Test tooling ([testing.md](testing.md)): `insta` for snapshot tests, a nextest config with timeouts for hung tests.
- [x] Dev environment: `just dev` starts the dev Postgres and a Forgejo container, seeded by `dev/forgejo.sh` (admin user, token, Kiln's repository pushed into it); `kiln-server` and the runner run from cargo on the host, so every URL is `localhost`. Phase 4 uses Forgejo only as the git host: runs clone over HTTP. Throwaway Forgejo containers in tests come with the adapter in Phase 5.
- [x] `RunnerService` on the server (`crates/kiln-server/src/runners.rs`):
  - [x] `RegisterRunner`: the registration token from `KILN_RUNNER_TOKEN`, stored hashed, exchanged for a runner credential; labels and capabilities;
  - [x] `Sync`: long poll woken by `NOTIFY` (one channel, the org in the payload), dispatch by `runs-on` labels and capabilities (jobs have no pool: a pool is runner-side configuration), lease renewal, lost-reply requeue;
  - [x] `PushJobEvents`: sequence numbers, retries ignored, cancel in the reply;
  - [x] `CompleteJob`: idempotent; stale leases rejected; outputs must be the job's own uploads;
  - [x] `PrepareUpload` for job outputs.
- [x] Lease watcher (under an advisory lock): requeue, or `lost` for running jobs that don't allow a retry and after `max_attempts` (Phase 4.5 replaced `lost` with an `error` result).
- [x] `kiln runner` supervisor (then `crates/kiln/src/runner/`; since 2026-11-26 the `kiln-runner` binary, `crates/kiln-runner/`):
  - [x] the register and sync loop;
  - [x] checks out the commit and starts job processes (now `kiln-runner job`);
  - [x] forwards events, uploads and downloads outputs; answers step-cache lookups with a miss;
  - [x] cancels its own jobs when their leases can't be renewed; the first Ctrl-C drains, the second abandons running jobs to lease expiry.
- [x] Logs, the simple version:
  - [x] **one log per job**: the setup log, then each step's log, as one byte stream. Each step's start offset is stored with the step (`steps.log_offset`), so per-step views and `step#L142` addresses come from offsets (GitLab's job trace with sections). `LogChunk` offsets count from the start of the job log;
  - [x] the server keeps each running job's log in memory and writes the complete log to blob storage when the job ends;
  - [x] one server only; fan-out across servers comes with multiple servers (milestone 4).
- [x] CLI, on the REST API ([rest-api.md](rest-api.md)):
  - [x] `kiln run list`;
  - [x] `kiln logs <project>#<number> [-f]`: `-f` polls the log endpoint with byte offsets until the run ends;
  - [x] `kiln cancel <project>#<number>`.
- [x] `compose.yaml` gains a `kiln runner`.
- [x] One fault test: kill a runner mid-job; the lease expires and the job is requeued.

Decisions made along the way:
- **Lock order.** Every transaction that changes a job's status locks its run first, as `advance` does. Dispatch picks candidate jobs without locking, locks a candidate's run with `SKIP LOCKED` (moving on if another transaction has it), then claims the job if it is still queued. This replaces the single `UPDATE … SKIP LOCKED` statement first planned, which locked the job before the run and could deadlock against a concurrent cancel.
- **A retried attempt's containers get their own names** (`kiln-<run>-<job>-<attempt>`): the end-to-end fault test found that a requeued job can land on the same machine while the lost attempt's container is still being removed.
- **A cancelled job process reports its end only once Docker has removed its containers**, so the supervisor never deletes a workspace a container still uses.
- Runner credentials last 30 days and aren't renewed yet; a runner whose credential is refused registers again. Runners speak plain `http` until phase 7 (TLS).

**Demo:** `kiln trigger` on Kiln's repository in the dev Forgejo; a `kiln runner` runs the whole pipeline; `kiln logs -f` follows it from another terminal; `kiln cancel` stops a second run within the grace period. Done 2026-11-19: by hand, Kiln's full pipeline (`protos`, `celcheck`, `lint`, `test`, `build`) succeeded on the dev server from the dev Forgejo, and cancelling run #1 stopped its running `protos` job; automated in `crates/kiln/tests/it/runner.rs` (a pipeline with outputs, `kiln logs -f`, `kiln cancel`, a killed runner) and `crates/kiln-server/tests/it/runners.rs` (the protocol with a fake runner).

## Phase 4.5: The job model
Phase 4 left jobs with one `status` that mixed where a job is with how it ended. After researching GitHub Actions, Buildkite, GitLab, Argo and Concourse, the model became (server-state.md, section 3):
- [x] **Status split from outcome:** a small `status` (`pending`, `waiting` reserved, `queued`, `assigned`, `running`, `canceling`, `ended`), plus a `result` (`success`, `failure`, `error`, `cancelled`, `skipped`, `timed_out` reserved) and a `reason_code`. The code decides the result (`kiln_api::ReasonCode::result`): the engine and runners report codes, and the server derives `error` from them. Runs get `status`, `result` and `attempt`.
- [x] **Every attempt kept:** `job_attempts` rows, never changed once ended; `GET …/jobs/{job}` shows them, and `…/log?attempt=` reads an earlier attempt's log.
- [x] **Only infrastructure errors are retried automatically:** an assignment that never started costs no attempt (capped at 10, then `runner_error`); `max_attempts` counts started attempts; user failures are never retried.
- [x] **Rerun failed jobs** as the run's next attempt (`POST …/rerun`, `kiln rerun`, `KILN_RUN_ATTEMPT`); jobs that succeeded keep their results and outputs.
- [x] **In-between states:** `canceling` while runners stop a cancelled run's jobs; the `no_runner` hint on queued jobs and the 24 h queue timeout; runners not seen for 10 minutes marked `gone`.

Decisions made along the way:
- **`/api/v1` changed in place** rather than starting `/api/v2`: nothing outside this repository uses it yet. v1 may break until 0.1 (rest-api.md), and `just breaking` flagged this change once.
- **CEL keeps four values** for `jobs.<name>.result`: `error` and `timed_out` read as `failure`, so the pipeline format didn't change.
- The `version` columns stay, documented as change counters for live views.

**Demo:** a failing job shows `ended failure` with its reason code; `kiln rerun` reruns only it and its dependents as attempt 2; a cancelled run shows `canceling`, then `cancelled`; a killed runner's job shows a `runner_lost` attempt and then succeeds on another runner. Automated in `crates/kiln/tests/it/runner.rs`, `crates/kiln-server/tests/it/{runners,scheduler,runs}.rs` and `crates/kiln-store/tests/it/`.

## Phase 5: Kiln builds itself on every push
- [x] Docker inside jobs (`docker: true`, [ADR-0012](../adr/0012-docker-in-jobs.md), execution.md §3): a privileged `docker:dind` sidecar per job whose network namespace the job shares, with the workspace and `/tmp` at the same paths, so Kiln's own Docker and Postgres tests run unchanged. Kiln's `test` job sets `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB`. Runners opt in with `--allow-docker` (capability `dind`).
- [x] A forge adapter interface (`kiln-forge`, [forges.md](forges.md)), shaped by Woodpecker's, and its first implementation for Forgejo, the dev forge:
  - [x] webhooks in (push, pull request, tag), verified, and converted to `kiln.v1.Event`; the event schema is checked against real Forgejo payloads ([pipeline-format.md](pipeline-format.md), open question 1);
  - [x] commit statuses out, one per job (`kiln/<job>`), through an outbox the scheduler fills;
  - [x] `on:` filters decide whether a webhook starts a run.
- [x] Forge tests ([testing.md](testing.md), section 3): recorded payloads in `crates/kiln-forge/tests/fixtures/forgejo/` (`just record-forgejo-fixtures`), a fake forge (wiremock, and `TestForge` for the server), and an end-to-end test against a real Forgejo container (`crates/kiln/tests/it/forgejo.rs`).

Decisions made along the way (user, 2026-11-21, after researching GitLab, Forgejo, Woodpecker, Buildkite, Sysbox):
- **A Docker daemon per job, not the host's socket:** the socket is root on the runner, and Kiln's tests break on it (ports published on the host's loopback, bind mounts resolved on the host). Sysbox can replace `--privileged` later.
- **One commit status per job**, not per run.
- **One Forgejo in the server's config** (URL, token, webhook secret); `dev/forgejo.sh` creates the dev webhook. Webhooks created by Kiln come with the org config repo.
- **`changed_files` from git on the server:** Forgejo caps push payloads at 15 commits and lists no files for pull requests. A base it can't fetch counts every file as changed.
- **Webhooks are stored, then processed in the background:** Forgejo waits 5 s and never retries. Deliveries are deduplicated by their ID, and a delivery is marked done in its run's transaction.
- **Fork pull requests don't run yet**, until they can be approved.
- Found along the way: Forgejo sends a `delete` event, not a push, when a branch is deleted; it lists a commit's statuses in no useful order (the combined status gives the latest per context); a new branch's push and a pull request update for it arrive together, and `on:` decides between them.

**Demo:** a push to Kiln's repository in the dev Forgejo runs Kiln's full pipeline, tests included, on its own server, and the commit shows the result. Done 2026-11-21: by hand, `just dev`, `just dev-server`, `just dev-runner`, then a push; automated in `crates/kiln/tests/it/forgejo.rs`, `crates/kiln-server/tests/it/webhooks.rs` and `crates/kiln-forge/tests/it/`.

## Phase 6: The step cache on the server
- [x] `LookupCache` and `CommitCache`; the supervisor fetches and stores entries through signed URLs, and checks what it downloads against the entry's SHA-256.
- [x] Cache scopes by ref (runner-protocol.md §8): jobs write only their own ref's scope; pull requests read the default branch's scope and never write it. The server picks the scopes from the stored run, never from a branch name. Tag runs use no cache at all.
- [x] Retention: entries unused for 7 days are deleted, and each scope has a size cap (10 GiB by default) that evicts its own least recently used entries, so pull requests can't push the default branch's entries out. Orphaned blobs are swept.
- [x] Dependency cache ([pipeline-format.md](pipeline-format.md), section 7): job-level `cache:` with presets (`cache: [rust]`) or `{paths, key_files}`, restored before the first step that runs and saved after a successful job, with fallback to the newest entry of the same family. Presets `rust`, `go`, `npm` and `pip` are built into Kiln for now; `kiln plan --expand` shows what they expand to.
- [x] Tests: two runners racing on one cache key; a fork pull request trying to write the default branch's scope; a tag run; hostile archives; retention.

Decisions made along the way (user, 2026-11-22, after researching GitHub Actions, GitLab, Buildkite, CircleCI, Nx, Bazel and the cache-poisoning attacks: [research/caching.md](../research/caching.md)):
- **The dependency cache comes in this phase**, with the step cache, sharing its storage.
- **Presets are built into Kiln** until components are published as OCI artifacts; the YAML won't change.
- **The `rust` preset caches only cargo's registry and git checkouts**, not `target/`.
- **7 days unused, and a cap per scope.**
- **Tag runs never use a cache**, so releases are built from scratch (SLSA L3).

**Demo:** pushing a commit that only changes docs skips Kiln's `test` step on the server, and Kiln's own jobs restore their cargo and Go downloads instead of fetching them.
Done 2026-11-22: by hand, `just dev`, `just dev-server`, `just dev-runner`, a push of master (`kiln#2`), then a commit changing only `README.md` (`kiln#3`): `celcheck`'s build and `test`'s `cargo test` were `cached`, `test` restored nothing, `protos`, `lint` and `build` restored their caches, and every commit status was green. Automated in `crates/kiln/tests/it/runner.rs`, `crates/kiln-server/tests/it/cache.rs`, `crates/kiln-store/tests/it/cache.rs` and `crates/kiln-engine/tests/it/docker.rs`.

Found along the way: Go leaves its module cache read-only, so paths are made owner-writable before they are copied out; the `test` step's inputs only listed `*.rs`, so a change to a `Cargo.toml`, a migration or `.sqlx/` would have been skipped. They now list the directories the tests read.

**Done when:** every item in phases 1–6 is checked. **That completes milestone 1.**

## Phase 7: Hardening (milestone 2)
Planned 2026-11-22 after researching GitHub, GitLab, Buildkite, Forgejo, CircleCI, Drone and Woodpecker ([ADR-0013](../adr/0013-runner-identity-and-job-tokens.md), [ADR-0014](../adr/0014-git-through-the-server.md)).

- [x] Registration tokens (`kreg_`) through the admin API and `kiln runner-tokens`: per pool, reusable or one-time, optional expiry. `KILN_RUNNER_TOKEN` stays as a bootstrap token.
- [x] Runner identity is an Ed25519 key pair kept in a state directory; 1 h access tokens (`kacc_`) from `GetAccessToken` with a signed JWT assertion; a restarted runner keeps its identity and its jobs; `DELETE /api/v1/runners/{id}` deregisters one.
- [x] Job tokens (`kjob_`), valid while their job's lease is, for the job's RPCs and its clone.
- [x] Private repositories: runners clone through the server's git proxy with the job token; the server reads pipelines with its forge token. No forge credential reaches a runner.
- [x] Push-back: a step grant `push: [ref patterns]`, enforced by the proxy, never on pull requests; pushes Kiln's jobs made through the proxy start no runs.
- [x] TLS:
  - [x] `kiln` and `kiln runner` refuse plain `http://` to hosts other than localhost, unless given `--insecure-http`, so tokens never cross the network in the clear;
  - [x] a custom CA on the clients (`--ca-cert`), as well as the system trust store, and for git;
  - [x] built-in TLS on the server with rustls (`KILN_TLS_CERT`, `KILN_TLS_KEY`, reloaded on SIGHUP), so the Compose setup needs no reverse proxy; one behind a proxy still works. No ACME: most CI servers aren't public.
- [x] Ephemeral runners (`--ephemeral`): one job, key in memory, refused afterwards. Binding a one-time token to one specific job waits for an autoscaler.
- [x] Fault tests:
  - [x] cut the runner's network: the runner fences itself before the server requeues, and the two copies don't overlap (`testing::TcpProxy`);
  - [x] restart the server mid-run: no state is lost, except the logs of jobs that were running (phase 8 makes those durable) (`TestServer::restart`);
  - [x] duplicate and late `CompleteJob` and `PushJobEvents` calls; job tokens after their job ends; replayed assertions; pushes outside a grant.
- [x] End-to-end suite run by Kiln's own pipeline: push to a private repository on a throwaway Forgejo, the real runner clones it over TLS, a step pushes a tag back, the commit gets its status, and the tag starts no run.

Moved out: `NOTIFY` wake-ups per pool wait for pools declared in the org config repo; until then there is one channel per org.

Decisions made along the way:
- **No `jsonwebtoken`.** With its pure-Rust backend it pulls in the `rsa` crate, which has an unfixed advisory, just for EdDSA. `kiln_proto::identity` is a small compact-JWS implementation on `ed25519-dalek` that accepts exactly one header (`EdDSA`) and verifies with `verify_strict`.
- **The audience is the server's public URL, returned at registration,** so a runner never has to guess it from the URL it was given.
- **A restarted runner sends what it is** (`RunnerInfo`: labels, slots, version) with every `GetAccessToken`, so changing a runner's labels needs no new registration.
- **The loop guard matches pushes, not accounts.** The plan said to ignore pushes by the forge token's user; but in a dev setup (and in the tests) that user also pushes by hand. The proxy records each ref and commit it forwards instead, and only that push event is ignored.
- **`.git` stays read-only in jobs** (execution.md), so a granted step pushes a commit to a new ref (`git push origin HEAD:refs/tags/v1.2.0`). Annotated tags made in the job need a writable `.git`.
- **Push tokens stay off command lines.** Docker got step variables as `--env K=V`, which `ps` shows; values that carry tokens now go as `--env NAME` with the value in the CLI's environment (`StepSpec.secret_env`).
- **Steps that push trust the server's CA too:** the runner's `--ca-cert` is copied into the job container and scoped to the proxy's URL.
- **The Compose runner sets `KILN_INSECURE_HTTP`** on Compose's own network; runners elsewhere use https.
- **Tests with real runners use 10 s leases** (`TestServer::e2e_settings`). With 3 s, a runner fenced jobs on a loaded machine, before phase 7 as after (measured against the pre-phase-7 code), and Kiln's own pipeline, which runs every test in one `cargo test` process, failed on it. Protocol tests with a fake runner keep 3 s.
- **Steps that push must reach the server's public URL from their container.** In Kiln's own pipeline the e2e runner's job containers were on a bridge network, where `127.0.0.1` isn't the server: the checkout worked, the push didn't. The Forgejo e2e runners use the host network, like the test Forgejo.

**Done when:** every item above is checked. Done 2026-11-22: `just test` (240 tests) and `kiln local run --network host` on Kiln's own pipeline pass.

## Phase 8: The real log hub (milestone 2)
Planned 2026-11-23 after looking at GitLab's trace chunks, Forgejo's running logs, Woodpecker, and SSE behind proxies.

- [x] Durable chunks: each `PushJobEvents` batch is one transaction that writes its log chunks to `log_chunks` and bumps the attempt's `events_seq` and `log_len`. `stored_seq` is then true after a restart, and the runner's existing retry resends the rest. No protocol change.
- [x] Step names come from the run's pipeline, not from memory, so they survive a restart too.
- [x] When an attempt ends, its chunks become one blob and are deleted; a sweeper archives any an interrupted server left behind. Reads come from the blob once it is stored, otherwise from the table, on any server.
- [x] `GET …/jobs/{job}/log/stream`: Server-Sent Events per job, resumed by byte offset (`Last-Event-ID`), with live chunks handed over in memory. A viewer that falls behind, or whose job's runner talks to another server, reads the table.
- [x] `kiln logs -f` follows running jobs over the stream.
- [x] Fault test: a server restart mid-run leaves the job's whole log intact.

Decisions:
- **Chunks wait in Postgres, not in blob segments.** A batch is then durable when it is acknowledged, with no new protocol field and no resend buffer on the runner, and a server that didn't receive a chunk can still serve it. Prior art: GitLab's `ci_build_trace_chunks` (its database store) and Forgejo's running logs in its database file system. Rows are only inserted and deleted, so vacuum reuses their space.
- **One stream per job.** Viewers of a popular job cost one in-memory broadcast; `kiln logs -f` opens a stream per running job.
- **Log text is JSON in SSE events,** because SSE treats a bare `\r` as a line break.

Fan-out across servers waits for multiple servers (milestone 4). It won't send a `NOTIFY` per chunk: `NOTIFY` takes a cluster-wide lock at commit, so the most frequent writes in the system would serialise commits ([Recall.ai, 2025](https://recall.ai/blog/postgres-listen-notify-does-not-scale)). Likely shape: a batched wake-up per job that carries only its ID and latest offset, the pattern Kiln already uses for jobs, webhooks and statuses. Until then, a stream whose job's runner talks to another server checks the table every second.

**Done when:** a run can be followed live, and its logs survive a server restart. Done 2026-11-23.

## Phase 9: The GitHub App (milestone 2)
Planned 2026-11-23 after reading GitHub's docs on Apps, check runs, webhooks and the manifest flow, and looking at Buildkite, CircleCI, Zuul and Probot ([ADR-0015](../adr/0015-github-app.md), [forges.md](forges.md) section 8).

- [x] Several forges per server: a Forgejo and a GitHub App side by side; webhooks at `…/webhooks/{forge}`; git credentials per repository, asked for when needed.
- [x] The status outbox posts check runs as well as commit statuses: it keeps the ID of what it posted, and each job attempt gets its own check run.
- [x] `kiln-forge::github`: App JWT (RS256 with `aws-lc-rs`; `ring` until KIL-140), installation tokens cached in memory, webhook signatures, push and pull request payloads, check runs.
- [x] "Re-run" on GitHub: `check_run` and `check_suite` `rerequested` rerun jobs in Kiln.
- [x] A repeated delivery that failed is processed again (GitHub's "Redeliver" keeps the delivery ID).
- [x] `kiln github setup`: the manifest flow from the admin's machine, writing the App's key and secret and printing the server config.
- [x] Tests: recorded GitHub payloads, a fake GitHub API for tokens and check runs, server tests for runs, reruns, forks and signatures.
- [x] Live check on github.com: a push and a pull request get check runs, "Re-run" starts a new attempt, a private repository clones through the proxy, a `push:` grant pushes a tag that starts no run.

Decisions made along the way:
- **The webhook secret needs 20 characters, not 32.** GitHub generates the App's secret in the manifest flow, so Kiln can't choose its length.
- **A rerun delivery is `done` with the first run it reran,** since a done delivery names a run; one that reran nothing is `ignored` with the reason.
- **GitHub's example payloads stand in for recorded ones** until the live check records real ones: `octokit/webhooks`' examples (MIT), in `crates/kiln-forge/tests/fixtures/github/`.
- **Git credentials are scoped to the installation's account** (`http.<github>/<owner>/.extraHeader`), so the header never goes to other accounts. Not to the one repository: git matches the URL segment by segment and clone URLs end in `.git`, so `…/<owner>/<name>/` never matched (found in the live check).
- **`just dev-github-setup <relay>`** registers a dev App whose webhooks go through a relay (smee.io), and `just dev-server` loads it.

**Done when:** a repository on GitHub with the App installed builds on every push and pull request, and shows each job as a check run that can be rerun from GitHub. Done 2026-11-23: by hand on a throwaway private repository, with the dev server behind a smee.io relay (`just dev-github-setup`). A push to main and a pull request got check runs; a failing `test` showed its step's error; "Re-run" started attempt 2 with new check runs; the pipeline was fetched and the repository cloned with installation tokens; a step with `push: ["refs/tags/v*"]` pushed a tag through the git proxy, and that push started no run. The check found two bugs, fixed in 5ced50a (one forge that didn't answer held up every forge's statuses) and 900e658 (the git credential's URL scope never matched `.git` clone URLs).

## Alongside: `kiln local run` for early users
`kiln local run` already works on its own: it runs Kiln pipelines locally, with the step cache. Putting it in front of a few people now tests the pipeline format, the hardest thing to change later, long before the server is ready.

- [x] `kiln local run` copies the working tree and `.git` once, when the run starts: edits made during a run no longer reach its later jobs (execution.md, section 4).
- [x] `kiln local run --files <dir>` (then `--outputs`; renamed when typed outputs came) copies each job's `files:` into `<dir>/<job>/` when the run ends.
- [x] Static Linux binaries: a `dist` job in `.kiln/pipeline.yaml` (tags and manual runs) builds `kiln` (and, since the runner split, `kiln-runner`) for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` with cargo-zigbuild (`.kiln/dist.sh` pins zig and cargo-zigbuild) into `dist/kiln-<version>-<target>.tar.gz` (and `kiln-runner-…`) and `dist/SHA256SUMS`. The `release` placeholder job is gone: publishing needs a GitHub token, so it's done by hand. Kiln has secrets now (milestone 3), so publishing from the pipeline can follow.
- [ ] A private GitHub repository, `itayporezky/kiln`, with releases: `just release <version>` tags, builds with `kiln local run --job dist --files`, and publishes a GitHub release. The first is `0.0.1-alpha.1`: under 0.1, since VISION.md still allows renaming Kiln before then.
- [x] `install.sh` (POSIX sh, shellcheck clean): downloads with `gh` when it is logged in, else with `GITHUB_TOKEN`, checks `SHA256SUMS`, installs to `~/.local/bin`.
- [x] [docs/getting-started.md](../getting-started.md): installing, a first pipeline, `kiln validate`/`plan`/`run`, events, caches, outputs, `docker: true`, logs, troubleshooting, and a GitHub Actions table. A test validates its pipelines. The README points to it.
- [ ] Collect feedback on the format (the "Pipeline format" issue template); record changes in `docs/design/pipeline-format.md`.

Decisions made along the way (2026-11-23):
- **Linux only for now** (x86_64 and arm64). Building for macOS on Linux needs Apple's SDK (Security.framework, for `rustls-native-certs`), and unsigned binaries meet Gatekeeper once they're downloaded by a browser; macOS waits for a Mac runner. No signing yet.
- **A private repository, so no plain `curl | sh`.** Release assets and the raw `install.sh` both need a token. Early users are invited to the repository and install with `gh`.
- **musl, not glibc.** Static musl binaries run on any distribution, so there's no oldest-glibc question. wasmtime, ring and rustls built for musl under zig without changes; so does aws-lc-sys, which replaced ring (KIL-140; `.kiln/dist.sh` checked for both targets on 2026-11-29). Had they not, the fallback was `x86_64-unknown-linux-gnu.2.28` (and the aarch64 one), built by zigbuild against an old glibc.
