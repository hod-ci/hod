# Walking skeleton (milestone 1): phases

Tracks the work for milestone 1 (ARCHITECTURE.md, Milestones): a manual trigger creates a run on `kiln-server`, `kiln runner` executes its jobs, and `kiln logs -f` follows them. One org, one admin token, Postgres (via Compose) and local disk. No web UI.

Decisions this builds on: [ADR-0008](../adr/0008-postgres.md) (Postgres), [ADR-0009](../adr/0009-blob-storage.md) (blob storage), [ADR-0010](../adr/0010-sync-engine-async-edges.md) (sync engine, async edges), [ADR-0011](../adr/0011-multi-org.md) (multi-org), and [runner-protocol.md](runner-protocol.md).

Each phase ends with something that runs. After every phase, `kiln run` on Kiln's own pipeline must still pass, and `just test` (which can't skip Docker or Postgres tests) must pass.

Order: the shortest path to Kiln running its own pipeline on its own server comes first (phases 3–4, with just enough logging to watch a run), then failure testing (5). The production-grade log hub (6) comes last and may move to milestone 2.

## Phase 1: Engine ready for the runner (no server)
- [x] Engine entry point that runs **one job** from an assignment (IR, event, job name, needed jobs' results and outputs).
- [x] Storage trait for step-cache entries and outputs. The local implementation is today's disk store.
- [x] `kiln run` rebuilt on the one-job entry point and the storage trait, with its behaviour unchanged.
- [x] Supervisor ↔ job pipe protocol: length-prefixed protobuf in an internal proto package (not `kiln.v1`).
- [x] `kiln runner job`: runs one job in a child process, sends events over the pipe, and asks the supervisor for cache and blob operations. SIGTERM cancels the job.

**Demo:** a test supervisor sends an assignment and receives the job's events over the pipe. Done 2026-11-19: `crates/kiln/tests/runner_job.rs`.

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

**Demo:** `docker compose up` starts Kiln and Postgres; the server creates its org, answers `/readyz`, and stores and serves a blob through a signed URL. Done 2026-11-19: `compose.yaml`, and `crates/kiln-server/tests/server.rs` for blobs.

## Phase 3: Trigger and plan
- [x] Design the public API: REST and JSON ([rest-api.md](rest-api.md), `api/openapi.json`), to trigger, get, list and cancel runs and to read a job's log from a byte offset (polled by `kiln logs -f`; streaming comes in phase 6). First built as Connect RPCs, then moved to REST before Phase 4.
- [x] The server fetches `.kiln/pipeline.yaml` at the commit with a shallow `git fetch`, compiles it in `spawn_blocking`, and stores the Run with its IR snapshot and its Jobs.
- [x] Scheduler (no background loop: it runs inside every transaction that changes a job, server-state.md §4):
  - [x] queues jobs whose `needs` are done;
  - [x] evaluates job-level `if:`;
  - [x] derives the Run's status from its Jobs.
- [x] `kiln trigger --repo URL --sha SHA` (with the admin token).

Decisions made along the way: a new `manual` event type, always allowed for now (`on.manual` and inputs come with scheduling.md); the project is created on the first trigger for a repository URL; the ref defaults to the remote's default branch; the server shells out to `git`, fenced in by `GIT_ALLOW_PROTOCOL` and `KILN_GIT_PROTOCOLS`.

**Demo:** `kiln trigger` creates a run whose first jobs wait in the queue. Done 2026-11-19: `crates/kiln/tests/trigger.rs` triggers Kiln's own pipeline (`celcheck` and `protos` queued, the rest pending); `crates/kiln-server/tests/scheduler.rs` drives runs to their end.

## Phase 4: Runners run jobs, and you can watch them
The fastest path to Kiln running its own pipeline on its own server, including the minimum needed to watch and stop a run.

- [ ] `RunnerService` on the server:
  - [ ] `RegisterRunner`: registration tokens stored hashed; capabilities; ephemeral runners;
  - [ ] `Sync`: long poll, `SKIP LOCKED` dispatch, `NOTIFY` wake-ups per pool, lease renewal, lost-reply requeue;
  - [ ] `PushJobEvents`: sequence numbers, retries ignored, cancel in the reply;
  - [ ] `CompleteJob`: idempotent; stale leases rejected;
  - [ ] `PrepareUpload`, `LookupCache`, `CommitCache`, with cache scopes by ref.
- [ ] Lease watcher (under an advisory lock): requeue rules, never retrying running deploy and concurrency-group jobs, `lost` after `max_attempts`.
- [ ] `kiln runner` supervisor:
  - [ ] the register and sync loop;
  - [ ] starts `kiln runner job` processes;
  - [ ] forwards events, uploads and downloads blobs;
  - [ ] cancels its own jobs when their leases can't be renewed.
- [ ] Logs, the simple version:
  - [ ] the server keeps each running job's log chunks in memory and writes the complete log to blob storage when the job ends;
  - [ ] one server only; fan-out across servers is phase 6.
- [ ] CLI:
  - [ ] `kiln runs`;
  - [ ] `kiln logs <project>#<number> [-f]`: `-f` polls the log endpoint with byte offsets until the run ends;
  - [ ] `kiln cancel <project>#<number>`;
  - all on the REST API ([rest-api.md](rest-api.md)).
- [ ] `compose.yaml` gains a `kiln runner`.

**Demo:** `kiln trigger` on Kiln's own repository; a `kiln runner` runs the whole pipeline; `kiln logs -f` follows it from another terminal; `kiln cancel` stops a second run within the grace period.

## Phase 5: Failure testing, and CI that can't skip
- [ ] Docker inside jobs (`docker: true`, execution.md §10 "Not yet"), so Kiln's own pipeline can run the Docker and Postgres tests. It then sets `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB`, which make those tests fail instead of skip. `just test` already sets both.
- [ ] Fault tests:
  - [ ] kill a runner mid-job: the lease expires, the job is requeued or ends `lost` per its kind;
  - [ ] cut the runner's network: the runner fences itself before the server requeues;
  - [ ] restart the server mid-run: no state is lost, except the logs of jobs that were running (phase 6 makes those durable);
  - [ ] duplicate and late `CompleteJob` and `PushJobEvents` calls;
  - [ ] two runners racing on one cache key;
  - [ ] a fork pull request trying to write the default branch's cache scope.
- [ ] End-to-end suite run by Kiln's own pipeline.

**Done when:** every item in phases 1–5 is checked and Kiln's pipeline runs on its own server, with its full test suite. **That completes milestone 1.**

## Phase 6: The real log hub (can move into milestone 2)
- [ ] Logs survive a server restart: chunks are flushed to blob storage as segments while the job runs, not only at the end.
- [ ] Several servers: chunks fan out with `LISTEN/NOTIFY`, so a viewer on any server sees a job running on any other.
- [ ] Logs stream (Server-Sent Events) instead of polling; `kiln logs -f` uses it.

**Done when:** a run can be followed live through any server, and its logs survive restarts. Next is milestone 2: the GitHub App, and Kiln building itself on every push.

## Alongside: `kiln run` for early users
`kiln run` already works on its own: it runs Kiln pipelines locally, with the step cache. Putting it in front of a few people now tests the pipeline format, the hardest thing to change later, long before the server is ready.

- [ ] Release binaries of `kiln` (Linux and macOS) and a short getting-started guide for writing `.kiln/pipeline.yaml`.
- [ ] Collect feedback on the format; record changes in `docs/design/pipeline-format.md`.
