# Runner protocol

How `kiln runner` and `kiln-server` talk: registration, getting work, leases, events and logs, cancellation, outputs and the step cache. The messages are in [`proto/kiln/v1/runner.proto`](../../proto/kiln/v1/runner.proto). Background: [prior art](../research/prior-art.md) (Semaphore's sync endpoint, Woodpecker's `Extend`, Buildkite's chunked logs, GitHub's job tokens).

## 1. Shape

- **The runner always calls the server.** It needs no inbound port, so it works behind NAT and firewalls.
- **Every call is unary** ConnectRPC over HTTP/1.1 or HTTP/2. There are no long-lived streams to break in corporate proxies, and every call can be retried safely: each carries an ID or a sequence number.
- **The server is in charge.** The runner reports what it is doing, and the server answers with what to do next (Semaphore's sync design). All scheduling decisions stay in the server's database.

| RPC | When | Purpose |
|---|---|---|
| `RegisterRunner` | once per runner start | Registration token → runner ID and credential |
| `Sync` | in a loop | Report state, renew leases, receive actions (run, cancel, stop) |
| `PushJobEvents` | while a job runs, about every 500 ms | Step events and log chunks, in order; the reply can cancel the job |
| `CompleteJob` | when a job ends | Final result, step results and the outputs manifest |
| `LookupCache` / `CommitCache` | per cached step | Check and fill the step cache in object storage |
| `PrepareUpload` | per output or cache entry | Get a presigned URL to upload a blob |

## 2. Registration and credentials

- An admin creates a **registration token** for a pool (pools come from the org config repo, [ADR-0003](../adr/0003-explicit-environments-and-runner-pools.md)). `kiln runner --server URL --token TOKEN` calls `RegisterRunner` with its name, labels, OS, architecture, version and number of job slots.
- The server returns a runner ID and a **runner credential** that expires (about 1 h). `Sync` hands out a fresh one before it expires. A runner that can't renew registers again.
- The server can refuse a version (`RegisterRunner` fails, or `Sync` answers `stop` with a reason), so old runners are upgraded instead of running jobs they don't understand.
- Every RPC except `RegisterRunner` sends the runner credential as a bearer token.

## 3. Getting work: `Sync`

The runner sends its full state: runner ID, free slots, and every job it is running with its lease ID. The server answers with a list of actions and the time of the next sync:

- `run_job`: a job assignment (section 4) with a new lease.
- `cancel_job`: stop this job (section 7).
- `stop`: drain and exit, for example on deregistration or a refused version.

**Long poll.** When the runner has free slots and the server has no work for it, the server holds the call up to 30 s and answers as soon as a matching job is queued. A busy runner with no free slots syncs at the heartbeat interval instead (default 10 s, chosen by the server).

**Dispatch** is one transaction: pick the oldest queued job whose `runs-on` labels the runner has, using `SELECT … FOR UPDATE SKIP LOCKED` ([ADR-0008](../adr/0008-postgres.md)), and move it to `assigned` with a lease. Several servers can dispatch at once.

**Lost replies.** If a `run_job` reply never reaches the runner, the runner's next `Sync` doesn't list the job. The server then requeues it at once, without waiting for the lease to expire. A job moves from `assigned` to `running` when a `Sync` or `PushJobEvents` first mentions it.

## 4. The job assignment

The runner runs one job with the same engine as `kiln run` (`crates/kiln-engine`). The assignment carries what the engine needs:

- job ID, attempt number and lease;
- the run's **pipeline IR snapshot** (`kiln.v1.Pipeline`), the event (`kiln.v1.Event`) and the job name;
- the results of the jobs it needs, for `jobs.*` in CEL;
- where to get the source: clone URL and commit SHA. Git authenticates with the job token;
- the outputs of the jobs it needs, as presigned download URLs;
- the pool's default image;
- a **job token**: valid only for this job, it expires when the job ends. It is used for the clone and, later, OIDC tokens and artifact uploads.

**Who evaluates what.** The server decides whether a job runs (its `if:` and the `needs` results) and only assigns jobs that run. The runner evaluates everything inside the job, as `kiln run` does: `image`, `env`, step `if:` and step `env`. Vars are evaluated from the IR and event on both sides; they are deterministic.

Later: secrets (sent to the runner encrypted to its key pair), and the job payload signed by the server.

## 5. Leases

- Each assignment has a lease that expires after 3 × the heartbeat interval. Each `Sync` that lists the job renews it.
- If a lease expires, the server's watcher (a background loop guarded by an advisory lock) requeues the job with `attempt + 1`, up to `max_attempts`. After that the job ends as `lost`.
- A runner that reports a job whose lease is gone gets `cancel_job` and drops it. `PushJobEvents` and `CompleteJob` with a stale lease fail with `FAILED_PRECONDITION`, so a job that was requeued can't be completed twice.

## 6. Events and logs: `PushJobEvents`

- The runner buffers the job's events and sends them in batches every 500 ms or 64 KB, whichever comes first (the server can change both in the reply).
- Every event in a job has a **sequence number**, and log chunks carry the step index and the byte offset in that step's log. The server stores events in order and ignores sequence numbers it already has, so a retried batch is harmless. The reply says the last sequence number stored.
- Event kinds: step started, step finished (outcome, exit code, cache hit, duration) and a log chunk (raw bytes, ANSI codes kept). Secrets are masked on the runner before anything is sent.
- The server appends log chunks to a hot buffer, fans them out to live viewers and flushes complete logs to object storage (ARCHITECTURE.md, Logs).

## 7. Cancellation

The server cancels a job through the reply to `PushJobEvents` (within about 500 ms while the job runs) or through `cancel_job` in `Sync`. The runner stops the job as Ctrl-C does locally ([execution.md](execution.md), section 8): running steps are interrupted, containers are removed, and the job is completed as `cancelled`.

## 8. Outputs and the step cache

Blobs never go through the server. They go straight to object storage with presigned URLs.

- **Outputs.** When the job succeeds, the runner packs each step's declared outputs into a tar archive, asks `PrepareUpload` for a URL, uploads it, and lists the archives in `CompleteJob`. Jobs that need this one receive download URLs in their assignment.
- **Step cache.** For a step with `cache:`, the runner computes the cache key as the engine does today and calls `LookupCache`. On a hit the reply has a download URL for the stored outputs, and the step is skipped. On a miss the runner runs the step, uploads its outputs, and calls `CommitCache`. Committing is first writer wins, so racing runners are harmless.

## 9. The runner process

`kiln runner` is a supervisor. It runs the `RegisterRunner` and `Sync` loop and starts one child process per job (`kiln runner job`). A job that crashes or hangs can't take down the loop that renews other jobs' leases. The runner keeps no state between jobs: workspaces are deleted when a job ends, and a killed runner's jobs come back through lease expiry.

## 10. Not yet

- Secrets and encrypted job payloads; signed pipeline IR.
- Runner autoscaling (Kubernetes executor) and pools that don't take new work while draining.
- Streaming dispatch over a server stream as an optimisation over long polling.
- Debug sessions (`kiln debug <step>`) through the runner.
