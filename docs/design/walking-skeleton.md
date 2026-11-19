# Walking skeleton (milestone 1): phases

Tracks the work for milestone 1 (ARCHITECTURE.md, Milestones): a manual trigger creates a run on `kiln-server`, `kiln runner` executes its jobs, and `kiln logs -f` follows them. One org, one admin token, Postgres (via Compose) and local disk. No web UI.

Decisions this builds on: [ADR-0008](../adr/0008-postgres.md) (Postgres), [ADR-0009](../adr/0009-blob-storage.md) (blob storage), [ADR-0010](../adr/0010-sync-engine-async-edges.md) (sync engine, async edges), [ADR-0011](../adr/0011-multi-org.md) (multi-org), and [runner-protocol.md](runner-protocol.md).

Each phase ends with something that runs. After every phase, `kiln run` on Kiln's own pipeline must still pass.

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
- [ ] Design the public API (`proto/kiln/v1/api.proto`): `TriggerRun`, `GetRun`, `ListRuns`, `CancelRun`, `FollowLogs`, including how logs stream to the CLI.
- [ ] The server fetches `.kiln/pipeline.yaml` at the commit with a shallow `git fetch`, compiles it in `spawn_blocking`, and stores the Run with its IR snapshot and its Jobs.
- [ ] Scheduler loop:
  - [ ] queues jobs whose `needs` are done;
  - [ ] evaluates job-level `if:`;
  - [ ] derives the Run's status from its Jobs.
- [ ] `kiln trigger --repo URL --sha SHA` (with the admin token).

**Demo:** `kiln trigger` creates a run whose first jobs wait in the queue.

## Phase 4: Runners run jobs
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

**Demo:** Kiln's own pipeline, triggered on the server, runs to completion on a `kiln runner`.

## Phase 5: Logs and the CLI
- [ ] Log hub: hot buffer per job, fan-out across servers with `LISTEN/NOTIFY`, complete logs flushed to blob storage.
- [ ] `kiln logs -f <run>`, `kiln runs`, `kiln cancel <run>`.

**Demo:** follow a live run from another terminal, then cancel it, and see steps stop within the grace period.

## Phase 6: Failure testing
- [ ] Fault tests:
  - [ ] kill a runner mid-job: the lease expires, the job is requeued or ends `lost` per its kind;
  - [ ] cut the runner's network: the runner fences itself before the server requeues;
  - [ ] restart the server mid-run: no state is lost;
  - [ ] duplicate and late `CompleteJob` and `PushJobEvents` calls;
  - [ ] two runners racing on one cache key;
  - [ ] a fork pull request trying to write the default branch's cache scope.
- [ ] End-to-end suite run by Kiln's own pipeline. It needs Docker inside a job (`docker: true` in execution.md §10 "Not yet"), so that may move earlier.

**Done when:** every item above is checked and Kiln's pipeline runs on its own server. Next is milestone 2: the GitHub App, and Kiln building itself on every push.
