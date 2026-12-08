# Runner protocol

How the runner (`hod-runner`, which people start with `hod runner start`) and `hod-server` talk: registration, getting work, leases, events and logs, cancellation, job files and the step cache. The messages are in [`proto/hod/runner/v1/runner.proto`](../proto/hod/runner/v1/runner.proto). Background: [prior art](research/prior-art.md) (Semaphore's sync endpoint, Woodpecker's `Extend`, Buildkite's chunked logs, GitLab's long polling, GitHub's job tokens and just-in-time runners).

## 1. Shape

- **The runner always calls the server.** It needs no inbound port, so it works behind NAT and firewalls.
- **Every call is unary** ConnectRPC over HTTP/1.1 or HTTP/2. There are no long-lived streams to break in corporate proxies, and every call can be retried safely: each carries an ID or a sequence number.
- **The server is in charge.** The runner reports what it is doing, and the server answers with what to do next (Semaphore's sync design). All scheduling decisions stay in the server's database ([ADR-0008](adr/0008-postgres.md)).

| RPC | When | Purpose |
|---|---|---|
| `RegisterRunner` | once per runner identity | Registration token and public key → runner ID and a first access token |
| `GetAccessToken` | about once an hour | Assertion signed with the runner's key → access token |
| `Sync` | in a loop | Report state, renew leases, receive actions (run, cancel, stop) |
| `PushJobEvents` | while a job runs, about every 500 ms | Step events and log chunks, in order; the reply can cancel the job |
| `CompleteJob` | when a job ends | Final result, the files manifest and the output values |
| `LookupCache` / `CommitCache` | per cached step | Check and fill the step cache |
| `PrepareUpload` | per files archive or cache entry | Get a URL to upload a blob to |
| `MintIdentity` | per `identity:` grant, before the step and at about 80% of each token's life | A signed OIDC token for the step ([secrets.md](secrets.md), phase S6) |

## 2. Registration and credentials

Background: [ADR-0013](adr/0013-runner-identity-and-job-tokens.md).

- An admin creates a **registration token** (`hod_reg_…`) for a pool, reusable or one-time, with an optional expiry: `POST /api/v1/orgs/{org}/runner-tokens`, or `hod runner tokens create`. Pools and tokens belong to one org ([ADR-0011](adr/0011-multi-org.md)). Until pools are declared in the org config repo ([ADR-0003](adr/0003-explicit-environments-and-runner-pools.md)), a token names its pool freely; the server's `HOD_RUNNER_TOKEN`, if set, is a bootstrap token for the pool `default`, and `HOD_RUNNER_TOKEN_UNPROTECTED` for the pool `unprotected`.
- **Every token has a trust, `protected` or `unprotected`** (required when one is created), and the runners registered with it keep it (`runners.trust`). Dispatch gives a runner only the jobs of its trust: protected runs' (the default branch and tags, `jobs.protected`) to protected runners, all others to unprotected ones (KIL-198). A runner can't say what it is: the token decides, so a pull request's job never lands where a release job's secrets and job tokens are.
- **A runner's identity is an Ed25519 key pair.** On first start, `hod runner start --server URL` (with the token in `HOD_RUNNER_TOKEN`) generates a key and calls `RegisterRunner` with:
  - the registration token and the public key (32 bytes);
  - its name, labels, OS and architecture;
  - its version and **capabilities**, the features it supports: today `docker` (the Docker executor) and, with `--allow-docker`, `dind` (Docker daemons for `docker: true` jobs, [ADR-0012](adr/0012-docker-in-jobs.md)); later `host`, `outputs-v1` and so on;
  - its number of job slots;
  - whether it is **ephemeral**.
- The server returns a runner ID and a first **access token**. The runner keeps its ID and private key in its state directory (`--state-dir`, by default `$XDG_STATE_HOME/hod/runner`; the key file is readable only by its user), so a restarted runner keeps its identity and the jobs it was running.
- **Access tokens** (`hod_runner_…`) last 1 h. Before one expires (at two thirds of its life), the runner calls `GetAccessToken` with a JWT ([RFC 7523](https://www.rfc-editor.org/rfc/rfc7523)) signed with its key: `iss` and `sub` are the runner ID, `aud` the server's public URL, `exp` at most 5 minutes away, and a `jti` the server remembers until then, so an assertion can't be replayed. A runner registers again only when the server refuses its key (`UNAUTHENTICATED`, the same for every unknown runner, bad signature, malformed assertion or wrong audience): it was deregistered (`DELETE /api/v1/orgs/{org}/runners/{id}`), or offline for longer than `HOD_RUNNER_FORGET` (14 days by default) and marked `gone`. The refusal names that time, and the runner prints it. It keeps its identity until the new registration succeeds; without `HOD_RUNNER_TOKEN` it exits, keeping it, so a restart works once the cause is fixed. An assertion signed with the runner's key that the server can't take now (its times, which a clock that is off gets wrong, or a reused `jti`) gets `FAILED_PRECONDITION` with the reason and the server's time: the runner keeps its key and tries again. Both calls time out after 30 s, and the runner keeps fencing its jobs while it renews or registers (section 5).
- Every RPC except `RegisterRunner` and `GetAccessToken` sends a bearer token. `Sync` takes the runner's access token. A job's own RPCs (`PushJobEvents`, `CompleteJob`, `LookupCache`, `CommitCache`, `PrepareUpload` and `MintIdentity`) take only that job's **job token** (section 4): it names the job and its lease, so the requests carry no lease, and a long job finishes even if the runner's access token lapsed. A job token for another job is refused with `PERMISSION_DENIED`, a dead one (the job ended, or went to another runner) with `UNAUTHENTICATED`.
- Tokens are random, carry a prefix (`hod_reg_`, `hod_runner_`, `hod_job_`, `hod_push_`) so secret scanners can recognise them, and are stored only as SHA-256 hashes.
- **Ephemeral runners** (`hod runner start --ephemeral`) keep their key in memory, take one job and exit; the server marks them `gone` when that job ends, and refuses their key from then on. With a **one-time registration token**, an autoscaler can start a runner with no long-lived secret on the machine (GitHub's just-in-time runners). This is the default for untrusted pull requests and autoscaled pools. Binding a one-time token to one specific job comes with an autoscaler.
- **Capabilities, not version checks.** The server assigns a job only to a runner whose capabilities cover what the job needs. A job with `docker: true` needs `dind`; while no online runner offers it, the queued job's reason says so. Old runners keep running the jobs they can. The server can still refuse a runner outright: `RegisterRunner` fails, or `Sync` answers `stop`.
- **A new IR field that a runner must act on comes with a capability**, and only jobs that use it need it: an older runner would ignore the unknown field and run the job wrongly. Fields only the server acts on (`retry:`, a job's `allow_failure:`, `concurrency:`) need none. What the IR has before the first release (services, step timeouts, a step's `allow_failure:`) is the baseline every runner supports.
- **Where runners come from.** The runner is a binary of its own, `hod-runner` ([ADR-0007](adr/0007-rust.md)), and each server hands out the builds of its version (`GET /api/v1/runner-downloads`, no token), which `hod runner start` installs when there's no `hod-runner` on `PATH`. So a runner started that way is the server's version; other runners still work through capabilities.
- **Until the first release, the protocol changes in place**: no runner has shipped, server and runner come from one commit, and `runner.proto` and the job process's protocol are renumbered freely. From the first release, fields are only added, and removed ones reserved. The pipeline IR and the event are stored with each run, so their field numbers never change.

## 3. Getting work: `Sync`

The runner sends its full state: runner ID, free slots, and every job it is running with its lease. The server answers with:
- a list of actions:
  - `run_job`: a job assignment (section 4) with a new lease;
  - `cancel_job`: stop this job (section 7);
  - `stop`: drain and exit, for example on deregistration;
- the lease TTL granted to the listed jobs (section 5);
- the time of the next sync.

**Long poll.**
- When the runner has free slots and the server has no work for it, the server holds the call up to 30 s. A runner that is running jobs is held one heartbeat at most (15 s), so it hears that their leases were renewed well before it would fence them (section 5).
- 30 s stays under the common load-balancer and proxy idle timeouts (60 s on AWS ALB and nginx by default).
- A busy runner with no free slots syncs at the heartbeat interval instead: 15 s by default, chosen by the server.

**Waking held calls.**
- When a job is queued, the server sends `NOTIFY` on the org's channel (one channel per pool later, once pools are declared in the org config repo).
- A server holding calls for that org rechecks only those runners whose labels match the job.
- Every server holds calls only for the runners connected to it, so one `LISTEN` per server per channel is enough. This is GitLab's long-polling design, with Postgres in place of Redis.

**Dispatch**:
- list the oldest queued jobs of the runner's org whose `runs-on` labels and required capabilities the runner has, without locking them;
- for each candidate in turn, in its own transaction: lock the job's run with `SKIP LOCKED` (skipping a run another transaction is changing), move the job to `assigned` with a lease if it is still queued, and advance the run. A host job with secrets (`alone`, [secrets.md](secrets.md) phase S5) goes only to a runner that holds no job, and nothing else is dispatched beside it; a busy runner whose oldest candidate must run alone gets nothing newer, so it drains. Locking the run rather than the job keeps the lock order of every other transaction (run, then its jobs; server-state.md, section 4).

Jobs don't name a pool. A pool is runner-side configuration (executor, default image, registration tokens); jobs reach it through the labels its runners carry, and untrusted work is routed by labels such as `untrusted`.

Several servers can dispatch at once. Fairness between projects (so one busy project can't starve the rest) is a server policy and doesn't affect the protocol.

**Lost replies.**
- If a `run_job` reply never reaches the runner, the runner's next `Sync` doesn't list the job, and the server requeues it at once without waiting for the lease. The attempt never started, so it costs no retry (section 5).
- A job moves from `assigned` to `running` when a `Sync` or `PushJobEvents` first mentions it; that is when its attempt starts.

## 4. The job assignment

The runner runs one job with the same engine as `hod local run` ([ADR-0010](adr/0010-sync-engine-async-edges.md)). The assignment carries:
- job ID, its run's ID, attempt number and lease. The attempt counts every assignment of the job, across the run's attempts, so each attempt has its own log;
- the **run attempt** (`run_attempt`, from 1): rerunning a run's failed jobs starts its next attempt. The engine passes it to steps as `HOD_RUN_ATTEMPT`;
- the **job** (`hod.v1.Job`) from the run's pipeline IR snapshot, the pipeline's vars, and the event (`hod.v1.Event`). Other jobs aren't sent: the engine evaluates vars from the vars and the event exactly as it does locally;
- what `jobs.<name>` reads in CEL: the results of the jobs it needs, by job key, a matrix's instances already combined, with the outputs the job's expressions read (only those, so a job that needs a large matrix doesn't get 64 KiB from each instance);
- where to get the source: the commit SHA, the repository's own URL and, for repositories on the configured forge, the server's **git proxy** URL to clone from, authenticated by the job token ([ADR-0014](adr/0014-git-through-the-server.md)). The supervisor fetches through gitoxide with the token in an `Authorization` header sent to the proxy only, never in a URL, `.git/config` or a command line, and `origin` is the repository's own URL afterwards;
- the jobs it needs, a matrix's instances one by one, in the order their files are laid into the workspace, with their files as download URLs;
- the pool's default image, the **cancel grace period** (section 7), and the job's time limits: the server's default for a job without `timeout:` and its cap (`job_timeout_ms`, `max_job_timeout_ms`; [pipeline-format.md](pipeline-format.md), section 13);
- a **job token** (`hod_job_…`): valid only while this job is assigned or running under this lease, so ending or requeueing the job revokes it. It authenticates the clone, the job's RPCs and its OIDC token requests (`MintIdentity`). The supervisor keeps it; the job process never sees it;
- a **push token** (`hod_push_…`) for each step granted `push:`, never on pull request runs. The engine gives that step alone the git config that sends `git push origin` through the proxy with the token, and the proxy refuses refs the step's patterns don't match;
- the **secrets** the job's steps are granted (`secrets`, a name and a value each), each once whatever the number of steps granted it: the job's IR says which steps get which, and under which variable. Only steps whose `if:` holds for what the server knows count. The server sends them only after checking that the run isn't a fork's and that each secret is set for the project or org-wide and its rule releases it to the run; otherwise the job ends with `secret` before it is sent ([secrets.md](secrets.md), section 5). The supervisor takes them out of the assignment it keeps and hands them to the job process in `JobStart`, wiping its copies; both processes disable core dumps and `ptrace` (`PR_SET_DUMPABLE`).

**Who evaluates what.**
- The server decides whether a job runs (its `if:` and the `needs` results) and only assigns jobs that run.
- The runner evaluates everything inside the job, as `hod local run` does: `image`, `env`, step `if:` and step `env`.
- Vars are evaluated from the IR and event on both sides; they are deterministic. The server also expands a matrix the job needs into its instances and combines their results, since the runner sees only its own job.

Later: secrets sent encrypted to the runner's key pair, and the job payload signed by the server. Until then the assignment is protected by TLS between the server and the runner.

## 5. Leases and lost runners

**Leases.**
- Each assignment gets a lease: a counter per job that only goes up (`jobs.lease_seq`). The runner sends it back in `Sync`; the job token stands for it in the job's own RPCs.
- Later, the lease can be passed to jobs as a fencing token for systems that check one, such as deploy locks.

**Renewal.**
- Each `Sync` that lists a job renews its lease for the TTL in the reply: by default 4 × the heartbeat interval, 60 s.
- The runner counts the TTL from when it **sent** the `Sync`, so its deadline is always a little earlier than the server's.
- It sets the end of the TTL aside for stopping the job: the cancel grace period (section 7) plus a 2 s margin, at most a third of the TTL. With the defaults, a 60 s TTL and a 10 s grace, the runner stops a job 48 s after the last successful `Sync` was sent. SIGKILL comes at 58 s, before the lease runs out on the server.

**The runner fences itself.**
- A lease expiring on the server doesn't stop a runner that can't reach the server. Its job keeps running, and if the server requeued it, two copies would run at once (Kleppmann's argument against leases without fencing).
- So the runner cancels its own job when its local deadline passes without a successful `Sync`. Because that deadline leaves time for the stop to finish, the job has stopped before the server can requeue it, and the two copies don't overlap.
- A job cancelled this way never completes; the server decides its fate.

**What the server does with expired leases.**
- A background watcher, guarded by an advisory lock, looks for expired leases. The attempt ends as `error` / `runner_lost`, and the job:
  - goes back to the queue for free if the attempt never started (it never reached `running`), up to 10 times per run attempt, after which it ends as `error` / `runner_error`, so a broken runner can't loop forever;
  - goes back to the queue if it had started, the job allows it (the default for ordinary jobs) and fewer than `max_attempts` (3) of its attempts have started in this run attempt (attempts that a `retry:` rule ran again don't count); otherwise it ends as `error` / `runner_lost`. Jobs in a concurrency group ([pipeline-format.md](pipeline-format.md), section 12) are never retried automatically once started, since they might still be running; deploy groups will do the same, unless the pipeline opts in;
  - ends `cancelled` if it was `canceling`.
- A job the runner completes with `failure`, `timed_out` or `error` is retried only by its pipeline's `retry:` rules ([pipeline-format.md](pipeline-format.md), section 13; [Buildkite's automatic retry rules, GitLab's `retry: when`](research/prior-art.md)): the server queues it again as a new attempt. People rerun failed jobs through the API (`hod run rerun`; server-state.md, section 4).
- A runner not seen for 10 minutes is **offline**: it gets no jobs, the runner list shows it as `offline`, and a queued job only it could take says no runner is online. Its key still works, so a machine that slept or rebooted comes back on its own. The watcher marks persistent runners offline for longer than `HOD_RUNNER_FORGET` (14 days, GitHub's default) `gone`, and ephemeral runners after the 10 minutes. It also ends jobs no runner took within 24 hours as `error` / `no_runner`.

**Stale leases.**
- A runner that reports a job whose lease is gone gets `cancel_job`.
- A job's RPCs after its lease is gone fail: the job token died with the lease (`UNAUTHENTICATED`), except that `CompleteJob` answers a retry (section 9).

## 6. Events and logs: `PushJobEvents`

- The runner buffers the job's events and sends them in batches every 500 ms or 64 KB, whichever comes first. The server can change the interval in the reply.
- Every event in a job has a **sequence number**. Log chunks also carry the step index, or the setup log flag for image pulls and checkout, plus their byte offset in the **job's log**.
- A job has one log: the setup log, then each step's log, as one byte stream. The server records where each step starts, so a step's log is a range of the job's log (GitLab's job trace with sections).
- The server stores events in order and ignores sequence numbers it already has, so a retried batch is harmless. The reply says the last sequence number stored, durably: a batch is one transaction, log chunks included. The runner keeps every event after it and sends them again, so a server restart loses nothing.
- Each **service** has a log of its own, written while the steps run: its chunks carry the service's name and offsets in that log. A chunk says whose output it is: a step's, the setup's or a service's (the `LogChunk.stream` oneof). A chunk with `hod: true` is a message from Hod itself (a cache hit, a retry, a timeout), never a program's output; the log hub flags its rows `hod` ([logs.md](logs.md), section 4). The executors' own messages (a step's timeout) still travel as program output.
- Event kinds:
  - step started;
  - step finished: outcome, exit code (unset when the step didn't run), duration;
  - service ready: name and image;
  - service exited: name and exit code, for a service that stopped while the job ran;
  - log chunk: raw bytes, ANSI codes kept.
- Secrets are masked on the runner before anything is sent.
- The server writes log chunks to `log_chunks`, and services' chunks and states to `service_log_chunks` and `job_services` ([server-state.md](server-state.md)); a service's log is cut off at 16 MiB, the job's at 64 MiB. It hands them to live viewers in memory, and joins each of an attempt's logs into a blob when it ends (ARCHITECTURE.md, Logs). Viewers on other servers read the table; batched wake-ups across servers come in milestone 4.

## 7. Cancellation

- Cancelling a run moves its assigned and running jobs to `canceling`. The server cancels each in the reply to `PushJobEvents` (within about 500 ms while the job runs) or with `cancel_job` in `Sync`.
- The runner stops the job as Ctrl-C does locally ([execution.md](execution.md), section 8):
  - the job process and every process it started (its process group: host steps, the docker CLI) get SIGTERM;
  - after the grace period from the assignment (default 10 s, Buildkite's default too) they get SIGKILL;
  - containers are removed;
  - the job is completed as `cancelled`.

## 8. Files, outputs and the step cache

Blobs never go through the server's RPCs. They go to blob storage with short-lived URLs ([ADR-0009](adr/0009-blob-storage.md)):
- with a cloud backend, these are the backend's presigned URLs;
- with local disk, they are URLs signed by the server for its own `/blobs/…` endpoint.

The runner can't tell the difference.

An upload URL accepts one content only: `PrepareUpload` takes the blob's size and SHA-256, and the URL is signed for both. More bytes are refused with 413 and other bytes with 400, and neither stores anything, so a URL that leaks, or is used again, can only write the same bytes. The server's own URLs sign the size and hash, and the server checks them as the bytes arrive. S3's sign an `x-amz-checksum-sha256` header, which S3 checks (as do Garage 1.0+ and MinIO): `PrepareUploadResponse.headers` lists the headers the PUT must send. `CompleteJob` and `CommitCache` also check that each blob is stored with the size the runner reports.

**Files.**
- When the job ends, the runner packs each step's declared files into a tar archive: all of them for a job that succeeded, the ones that exist otherwise ([execution.md](execution.md), section 5).
- It asks `PrepareUpload` for a URL, uploads the archive, and lists the archives in `CompleteJob`. A job attempt's archives may hold `HOD_JOB_FILES_LIMIT` (10 GiB) in all (they are stored as `<org>/files/<job>/<attempt>/<sha256>.tar.gz`, so earlier attempts' and runs' don't count): `PrepareUpload` reserves an archive's size when it signs the URL, so URLs not yet used count too, and refuses one that would go over (`FAILED_PRECONDITION`); the step fails with `storage`. The key is the content's, so preparing the same archive again, as a retried upload does, reserves nothing more. `CompleteJob` takes only the attempt's own archives.
- Jobs that need this one receive download URLs in their assignment.

**Outputs** (typed values, [pipeline-format.md](pipeline-format.md), section 15) are small, so they travel in the RPCs, not in blobs: a succeeded job's values go in `CompleteJob.outputs`, and the jobs that read them get them in `JobAssignment.job_results`. The server checks them again (names the job's steps declare, their types, 16 KiB each and 64 KiB per job). Outputs that fail the check end the job as a `failure` with `bad_output`, saying which check, and its outputs aren't stored (its files are, as any failed job's): a runner that disagrees with the server (another version) gets a clear failure, not a job left to time out as `runner_lost`.

**Caches**. Two kinds of entry go through the same RPCs, told apart by `kind`:
- **Step cache:** for a step with `cache.inputs`, the runner computes the key as the engine does locally and calls `LookupCache`. On a hit, the reply's `CacheHit` has a download URL for the stored files, and the step is skipped; on a miss it is unset. On a miss, the runner runs the step, uploads its files (`PrepareUpload` with `BLOB_KIND_CACHE`) and calls `CommitCache`.
- **Dependency cache:** for a job with `cache:` ([pipeline-format.md](pipeline-format.md), section 7), the lookup also sends the entry's `family`. Without an entry for the exact key, the server returns the newest entry of the same family, with `exact` false, and the runner saves a new entry after the job.
- The first commit for a key wins, so runners racing on the same key are harmless; the loser's blob is deleted.
- Before committing, the server checks that the blob is under the job's own prefix (`<org>/cache/<job>/`) and has the stated size. The runner checks every download against the entry's SHA-256, and unpacks only plain paths inside the target directory.

**Cache scopes stop cache poisoning.** A pull request must not be able to plant a cache entry that a release build later restores (the GitHub Actions cache-poisoning attacks, [research/caching.md](research/caching.md)). The server, not the runner, picks a job's scopes from its stored run (trigger, ref and event) and the project's default branch, and sends them in `JobAssignment.cache`. A branch's name alone is never trusted.

| Run | Writes | Reads |
|---|---|---|
| Push or manual run on the default branch | `refs/heads/<default>` | its own scope |
| Push or manual run on another branch `B` | `refs/heads/B` | `refs/heads/B`, then the default branch's |
| Pull request `N`, from a fork or not | `refs/pull/N` | `refs/pull/N`, then the default branch's |
| Tag, or any other trigger | nothing | nothing |
| A job holding a secret, an identity, or `push:` (outside pull requests), or with `fresh: true`, in any run | nothing | nothing |

- Only runs on the default branch write its scope. A pull request whose head branch is called `main` still writes `refs/pull/N`.
- A manual run without a ref runs the default branch, so it writes the default branch's scope. Only users who may trigger runs can do this.
- Tag runs use no cache, so releases are built from scratch (SLSA L3: one build must not be able to inject entries into another's cache). Unknown triggers are refused the same way, so a new trigger has no cache until it's given a row here.
- **A job that holds credentials builds from scratch** (KIL-197). Any job of a branch writes its scope, and the server can't check what an entry holds, only its blob's prefix and size. So a compromised low-trust job on the default branch could plant a dependency or step cache entry that the release job, which holds the publishing token, then restores and runs: TanStack's 2026 compromise went this way. Which jobs hold credentials is decided from the pipeline when the run is planned (`jobs.credentialed`, `hod_pipeline::holds_credentials`), whether or not the steps' `if:` would let them run.
- Without `JobAssignment.cache`, the runner runs with caching off; the server also refuses that job's cache lookups, commits and uploads.

Scopes live inside an org and project ([ADR-0011](adr/0011-multi-org.md)). Retention is the server's: entries unused for 7 days are deleted, and each scope has a size cap (10 GiB by default) that evicts that scope's least recently used entries, so a pull request can only evict its own.

## 9. Completing a job

- `CompleteJob` carries the outcome, the reason, the files manifest, the output values (only on success) and the last event sequence number sent. The runner sends every event before completing; if the server has stored fewer, it logs a warning and completes the job anyway (its log may be missing the end, for example after a server restart).
- The **outcome** (`JobOutcome`) is `SUCCESS`, or the reason code of why not, which decides whether the job ends as a `failure` (the pipeline's fault), an `error` (Hod's or the infrastructure's), `timed_out` or `cancelled`:
  - from the engine: `SCRIPT`, `OOM`, `MISSING_OUTPUT`, `BAD_OUTPUT`, `OUTPUT_CONFLICT`, `SECRET`, `EXPRESSION` (failures), `SETUP` (an error: image pull, container start, workspace), `STORAGE` (an error: fetching a needed job's files or storing its own), `TIMEOUT` and `CANCELLED`;
  - from the supervisor: `CHECKOUT` and `RUNNER_ERROR` (the job process died without a result), both errors;
  - `UNSPECIFIED` is refused with `INVALID_ARGUMENT`.

  Codes only the server decides (`condition`, `dependency`, `runner_lost`, `no_runner`, `superseded`) have no outcome. The codes and their results are listed in server-state.md, section 3.
- It is idempotent. A retry after a lost reply returns OK if this lease already completed the job with the same outcome (also when the job was queued again by a `retry:` rule). For this, `CompleteJob`, and no other RPC, takes a job token for 10 minutes after its attempt ended. A different outcome, or a lease given to another runner, fails with `FAILED_PRECONDITION`.

## 10. The runner process

- `hod-runner start` is an async supervisor. It runs the `RegisterRunner`, `GetAccessToken` and `Sync` loop, makes every network call and holds the credentials: its key, its access token and its jobs' tokens.
- Each job runs in a child process, `hod-runner job`, using the synchronous engine ([ADR-0010](adr/0010-sync-engine-async-edges.md)). The child has no network access and no credentials. It talks to the supervisor over a pipe with length-prefixed protobuf (`proto/hod/runner/internal/v1/job_process.proto`): it sends events, and asks for job files and cache entries to be fetched or stored, and for steps' OIDC tokens. A storage request is answered `found` (a directory), `not_found` or `stored`, and an identity request with the token and how long it has left. Either can get an error instead: `unavailable` (the server or blob store was unreachable or busy) or `failed` (anything else). The supervisor retries what may pass, twice, after 1 s and 4 s (as GitHub's and Buildkite's artifact uploads do), so an `unavailable` answer is final; the job then ends with `storage`.
- A job that crashes or hangs can't take down the loop that renews other jobs' leases.
- Each job process runs in a process group of its own. The supervisor cancels a job by sending SIGTERM to the group, and SIGKILL after the grace period. When the job process exits, the supervisor kills whatever is left in the group, such as a server a step left in the background. A terminal's Ctrl-C reaches only the supervisor, which decides what happens to its jobs.
- Apart from its identity, the runner keeps no state between jobs: workspaces are deleted when a job ends, and a killed runner's jobs come back through lease expiry.

## 11. Not yet

- Secrets sent encrypted to the runner's key, and signed job payloads and pipeline IR.
- Runner autoscaling (the Kubernetes executor); pools that stop taking new work while draining. (A `draining` runner already finishes its jobs and gets no new ones, but nothing sets that status yet.)
- Streaming dispatch over a server stream, as an optimisation over long polling.
- Debug sessions (`hod debug <step>`) through the runner.
- A step cache that also speaks Bazel's remote cache API.
