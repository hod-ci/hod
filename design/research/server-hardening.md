# Server hardening: code-sweep findings 1–3

Research, 2026-11-29. Follow-up to [code-sweep-2026-11-27.md](code-sweep-2026-11-27.md)
findings 1 (background loops die silently), 2 (plain-HTTP shutdown has no
deadline) and 3 (blob uploads have no size limit). Each section checks the
finding against the code at `b3561b9`, then looks at what other tools do,
then makes a recommendation. The choices still open are collected at the end.

All three findings still hold at `b3561b9`. The code also turned up three
smaller problems the sweep didn't list:

- The TLS certificate reload task has the same silent-death problem as the
  nine loops (`lib.rs:381-382`).
- `CompleteJob` takes the runner's word for each file archive's size and never
  checks the stored object (`runners.rs:893-912`). `CommitCache` already does
  this check (`cache.rs:270-284`).
- The `s3://` backend has no test at all. No MinIO, Garage or other
  S3-compatible store runs in the test suite.

---

## 1. Background loops can die without anyone noticing

### At `b3561b9`

`serve` (`crates/kiln-server/src/lib.rs:358`) spawns nine tasks and keeps
their handles only in `AbortOnDrop` (`lib.rs:338`). When TLS is on, it does
the same with the certificate reload task. Every one of these is an
`async fn(Arc<App>)` that loops forever. `listen` retries a dropped
connection itself (`lib.rs:308-313`). So the only way any of them ends is a
panic or a bug, and nothing notices when that happens. `/readyz` only pings
Postgres (`lib.rs:346`).

Every loop resumes from the database (leases, pending deliveries, queued
statuses, schedule fires, concurrency queues). A process restart loses
nothing except the work that was in flight.

### What others do

| System | When a background worker dies |
|---|---|
| Go servers in general (Woodpecker, Gitea/Forgejo, Concourse) | An unrecovered panic in any goroutine crashes the whole process. This is the language default, and these servers rely on it. |
| Woodpecker server | Runs its services in an `errgroup`: the first one to return an error cancels the rest, and the server exits. ([server.go mirror](https://huggingface.co/spaces/AUXteam/Git-Auto-Deploy/blob/main/cmd/server/server.go)) |
| Concourse (ifrit `grouper`) | "If a member exits before being signaled, the group propagates the termination signal" to the others, so the process stops. ([grouper docs](https://pkg.go.dev/github.com/tedsuo/ifrit/grouper?tab=doc)) |
| Kubernetes controller-runtime | When any registered runnable returns an error, the manager stops and the binary exits. The kubelet restarts it. |
| Erlang/OTP | A supervisor restarts the child (`one_for_one`). After too many restarts in a time window it gives up and lets its own parent restart it, eventually the node. |
| tokio | `UnhandledPanic::ShutdownRuntime` would do this for us, but it needs `tokio_unstable` and works on the current-thread runtime only. ([docs](https://docs.rs/tokio/1.52.2/tokio/runtime/enum.UnhandledPanic.html)) |
| Rust services generally | Put the tasks in a `JoinSet`, `select!` on `join_next()` next to the server, and treat an unexpected end as a fault. (Example: [phoxal's managed tasks](https://docs.rs/crate/phoxal/0.41.1/source/src/participant/managed.rs).) Restarting with backoff is the minority approach. ([taskvisor](https://docs.rs/crate/taskvisor/0.6.0)) |

`panic = "abort"` in the release profile is another way to make every panic
fatal. But it would also kill the process on a panic in a request handler
(today that only drops the one connection), and it skips the drain.

### Options

- **A. Exit the process (recommended).** Move the loops into a `JoinSet`.
  When one ends, log which loop it was and how it ended (a panic, or a return
  that should never happen). Then run the normal graceful shutdown from
  finding 2, so in-flight runner calls still finish, and exit with a non-zero
  code. Kubernetes, systemd and compose restart the process. Every loop
  resumes from the database, so nothing is lost. This is the policy of the Go
  CI servers and controller-runtime, and it is the least code.
- **B. Restart only the dead loop,** with backoff, plus a "loops healthy"
  flag for `/readyz`. More states, and a loop that panics on bad data in the
  database panics again on every restart.
- **C. OTP-style:** restart the loop up to N times in a window, then exit.
  The strongest policy, but the most code. Kiln has no other use for a
  supervisor tree.

Recommendation: **A**. Name the tasks (for example a `JoinSet` of
`(&'static str, JoinHandle)`, or `join_next_with_id` plus a map from ID to
name) so the exit log says "schedules::fire_loop panicked: …". Test it with
a loop that panics on a test hook: `serve` returns an error that names the
loop.

---

## 2. Shutdown without TLS has no deadline

### At `b3561b9`

The plain path (`lib.rs:376-379`) calls
`axum::serve(...).with_graceful_shutdown(shutdown)`. The TLS path
(`lib.rs:384-393`) calls `axum_server::Handle::graceful_shutdown(Some(30s))`.
On the plain path, these requests keep the server alive after SIGTERM:

| Request | How long it stays open |
|---|---|
| `GET …/log/stream` (SSE, `log_stream.rs`) | Until the job ends. `Follower::follow` only stops when the client goes away (`tx.closed()`, `log_stream.rs:113-118`). |
| Runner long poll | Up to 30 s (`runners.rs:77`). |
| Blob GET/PUT through the server | As long as the transfer takes. URLs live for 6 h (`runners.rs:41`). |

The client side is already ready for a cut stream. `kiln logs -f`
reconnects with `Last-Event-ID` (`kiln/src/logs.rs:211-230`), and runners
retry uploads with a fresh URL (`assignment.rs:837-846`).

### What others do

| System | Deadline |
|---|---|
| axum / hyper | No deadline. The maintainers' view is that axum can't know which connections to cut, so the application has to end its own long-lived streams. ([axum #2673](https://github.com/tokio-rs/axum/issues/2673), [hyper #2787](https://github.com/hyperium/hyper/issues/2787)) |
| Go `http.Server.Shutdown(ctx)` | Waits for active requests until the context's deadline. It doesn't track hijacked connections (WebSockets), so the application closes those itself. |
| Gitea / Forgejo | `GRACEFUL_HAMMER_TIME`: after that long, the "hammer" force-stops every request still running. ([graceful manager](https://git.fb1.uni-bremen.de/davrot/forgejo_backup/src/branch/forgejo/modules/graceful/server_hooks.go)) |
| Spring Boot | `server.shutdown=graceful`, and `spring.lifecycle.timeout-per-shutdown-phase` (30 s by default). |
| sse-starlette (Python) | Ends every open SSE stream when shutdown starts, and warns that streams hang otherwise. ([sse.py](https://sources.debian.org/src/python-sse-starlette/3.2.0-1/sse_starlette/sse.py)) |
| Orchestrators | Kubernetes sends SIGKILL `terminationGracePeriodSeconds` (30 s by default) after the preStop hook starts. `docker stop` waits 10 s. The usual advice is a preStop `sleep` so load balancers stop routing to the pod before it drains, with the app's own drain time plus the sleep kept under the grace period. ([GKE](https://cloud.google.com/blog/products/containers-kubernetes/kubernetes-best-practices-terminating-with-grace), [Linkerd](https://linkerd.io/2/tasks/graceful-shutdown)) |

### Proposal

1. **One serve path.** Serve plain HTTP through `axum_server` with a
   `Handle` too, so both paths share one `graceful_shutdown(Some(deadline))`
   call. The alternative, a `select!` around `axum::serve` with a sleep,
   leaves two shutdown code paths to keep in step.
2. **A `CancellationToken` on `App`** (`tokio_util::sync`, already a
   dependency), cancelled when shutdown starts:
   - `Follower::follow` selects on it and ends the stream. `kiln logs -f`
     reconnects from its last event ID, to another server or to this one
     after it restarts.
   - The runner long poll returns early with "no job", and the runner polls
     again.
   - Blob transfers aren't cut on purpose. They get the deadline like any
     other request.
3. **The deadline is a setting:** `KILN_SHUTDOWN_TIMEOUT` /
   `shutdown_timeout` in the config file. The default is an open choice (below). After
   the deadline, the server drops what is left, aborts the loops (as
   `AbortOnDrop` does today), and exits.
4. **Finding 1 uses the same path.** A dead loop starts the same drain.
5. **No built-in pre-drain delay.** Once the drain starts the listener is
   closed, so `/readyz` can't report anything. Delaying the drain is the
   orchestrator's job (a preStop `sleep`), so self-hosting.md documents it
   instead.
6. **Tests:**
   - An open log stream and a waiting long poll both end within the deadline
     after shutdown starts, on both the plain and the TLS path.
   - `serve` returns within the deadline even when a client never reads
     (for example a hung blob GET).

---

## 3. Blob uploads have no size limit

### At `b3561b9`

- `PUT /blobs/{key}` (`blobs.rs:268-296`) streams a raw `Body` into
  `object_store` with no count. `DefaultBodyLimit` doesn't apply to a raw
  `Body`.
- The local signature is `HMAC(method\nkey\nexp)` (`blobs.rs:240`). A URL can
  be reused for 6 h, and each upload overwrites the last.
- `PrepareUpload` (`runners.rs:1034-1078`) already gets `size` and `sha256`
  from the runner (`proto/kiln/runner/v1/runner.proto:506-514`):
  - For a cache upload, it checks `size` against the scope limit, but the URL
    doesn't hold the uploader to that size.
  - For a files upload, there is no cap at all.
- `CommitCache` checks the stored object's size with a `HEAD`
  (`cache.rs:270`). `CompleteJob` doesn't check file archives.
- With `s3://` storage, the URL comes from `object_store`'s
  `signed_url(method, path, ttl)`. It signs only `host`, so S3 accepts any
  body up to its 5 GB single-PUT limit.

### What others do

| System | How it limits uploads |
|---|---|
| GitHub Actions cache | The client declares the size when it reserves the entry. The server refuses entries over the limit; on GHES that check is in `ReserveCache`. Each repo gets 10 GB by default, with LRU eviction. ([changelog](https://github.blog/changelog/2025-11-20-github-actions-cache-size-can-now-exceed-10-gb-per-repository/)) |
| GitLab | Uploads go through Workhorse, which enforces "Maximum artifacts size (MB)" per job (100 MB by default, also set per project) and answers 413 "too large archive". nginx's `client_max_body_size` is a second limit. ([CI/CD limits](https://docs.gitlab.com/administration/cicd/limits/)) |
| Buildkite (managed store) | 10 GiB per artifact, 50 GiB in total per job, 5,000 artifacts per job. ([limits](https://buildkite.com/docs/platform/limits)) |
| S3, presigned PUT | Can't express a range. The options are signing an exact `Content-Length`, or checking the object after the upload. ([advancedweb](https://advancedweb.hu/differences-between-put-and-post-s3-signed-urls)) |
| S3, presigned POST | The policy's `content-length-range` sets a minimum and maximum. It applies to POST form uploads only; a PUT skips it. ([AWS](https://docs.aws.amazon.com/AmazonS3/latest/developerguide/HTTPPOSTForms.html), [fly.io thread](https://community.fly.io/t/content-length-range-doesnt-limit-file-upload/25260)) |
| S3, signed checksum | A presigned PUT can bind `x-amz-checksum-sha256`. S3 then rejects any body whose SHA-256 doesn't match (`BadDigest`). That pins the exact content, so it pins the size too. ([checking object integrity](https://docs.aws.amazon.com/AmazonS3/latest/userguide/checking-object-integrity-upload.md)) |

The `object_store` details, checked in the 0.14.2 source:

- Its SigV4 code **leaves `content-length` out of signed headers**
  (`aws/credential.rs:530`), so it can't sign an exact `Content-Length`.
- 0.14 has `Signer::signed_url_opts` with `SignedUrlOptions::signed_headers`,
  and the S3 store implements it (`aws/mod.rs:189`). Its own docs name
  `x-amz-checksum-sha256` as the intended use.

I read the source of the two common self-hosted stores (shallow clones,
2026-11-29). Both check a signed `x-amz-checksum-sha256` on PutObject, and
both refuse a body that doesn't match without storing it:

- **Garage**, checked at v2.6.0 (`1d61d21`):
  - `handle_put` (`src/api/s3/put.rs:71-78`) reads the header through
    `request_checksum_value` (`src/api/common/signature/checksum.rs:322`)
    and hashes the body as it streams.
  - `save_stream` calls `checksums.verify(&expected)` before it commits the
    object version (`put.rs` around line 286, commit at line 324). A
    mismatch returns `InvalidDigest` ("Failed to validate checksum for
    algorithm Sha256", `checksum.rs:206-214`), and `InterruptedCleanup`
    removes the blocks already written.
  - This path is the same for presigned and header-signed requests: it reads
    the request's headers, not the signature, and it doesn't depend on
    `UNSIGNED-PAYLOAD`. Signed headers must be present and match, or the
    SigV4 check fails (`payload.rs:104-111`).
  - **Since v1.0.0.** `put.rs` at v0.9.0 and v0.9.4 has no checksum code, so
    Garage 0.9 and older ignore the header.
- **MinIO**, checked at the last commit, `7aac2a2` (2026-02-12):
  - `PutObjectHandler` calls `hashReader.AddChecksum(r, false)` whenever the
    size is known (`cmd/object-handlers.go:2005-2011`); the runner always
    sends `Content-Length`. `GetContentChecksum` reads
    `x-amz-checksum-*` (`internal/hash/checksum.go:663`).
  - At EOF, the reader compares the digest and returns `ChecksumMismatch`
    (`internal/hash/reader.go:308-314`), which fails the PUT before the
    object is written.
  - The hash reader also holds the body to the declared size.
  - **The community repository is no longer maintained.** Its README says so
    and points to the commercial AIStor editions. Self-hosters on MinIO keep
    the check, but MinIO is a poor pick for Kiln's own S3 tests.

Not checked: Ceph RGW, SeaweedFS, Cloudflare R2, Backblaze B2, and older
MinIO releases. Kiln still has no S3-compatible store in its tests.

### Proposal

1. **Bind the content, not just a maximum.** The runner already sends the
   archive's size and SHA-256, and blobs are content-addressed in practice.
   So the URL should accept exactly that content:
   - **Local backend:** sign `PUT\nkey\nexp\nsize\nsha256`, and add `size`
     and `sha256` to the query. While streaming, count and hash the bytes:
     - Past `size`: answer 413, call `writer.abort()`, and store nothing.
     - At the end, a wrong size or hash: answer 400 and abort.

     A size declared up front is still checked as the body arrives.
   - **S3:** call `signed_url_opts` with `x-amz-checksum-sha256: <base64
     digest>` as a signed header. `PrepareUploadResponse` gets a `headers`
     map, and the runner sends those headers with the PUT (the local backend
     sends none). This is a runner-proto change; with the no-reserved rule,
     that's a new field number.
   - Because the URL only accepts that exact content, reusing it is harmless.
     It can only write the same bytes again, so no one-time nonce is needed.
2. **Caps at `PrepareUpload`.** It refuses before signing anything:
   - Cache: already capped by `scope_limit`.
   - Files: a new `job_files_limit` (`KILN_JOB_FILES_LIMIT`), counted over
     all of a job's file archives. The default is an open choice. Counting
     across a job needs a running total; the `files/<job>/` prefix in the
     store, or a counter column, can provide it.
3. **Check after the upload as well.** `CompleteJob` `HEAD`s each file archive
   and refuses a size mismatch, as `CommitCache` does. This also covers an
   S3-compatible store that ignores the checksum header.
4. **Later (Linear):** a per-org storage quota, which fits the SaaS plans in
   ADR-0011, and S3 multipart for archives over 5 GB.
5. **Tests:**
   - A PUT one byte over the signed size gets 413 and leaves no object.
   - A PUT with the right size but other bytes gets 400 and leaves no object.
   - A URL can't be reused with a different body.
   - A files upload over the cap is refused at `PrepareUpload`.
   - `CompleteJob` refuses a file archive whose stored size doesn't match.

   Possibly also an `s3://` integration test against a local Garage
   (actively maintained, and it checks the header since v1.0.0). That would
   test the S3 signing path, which no test covers today.

---

## Open choices

1. **When a loop dies:** exit after the drain (A, recommended), restart only
   that loop (B), or restart N times and then exit (C).
2. **Shutdown deadline default:**
   - 25 s (recommended): it fits Kubernetes' 30 s grace period with room for
     a short preStop sleep.
   - 30 s: matches the TLS path today, but a pod with the default grace
     period gets SIGKILLed right at the deadline.
   - 10 s: matches `docker stop`.

   Kiln's compose file doesn't set `stop_grace_period` yet, so `docker stop`
   would SIGKILL the server after 10 s. It should be set to cover the
   deadline.
3. **What an upload URL binds:**
   - Exact size and SHA-256 (recommended).
   - A maximum size only: simpler, but on S3 it needs presigned POST, which
     `object_store` doesn't offer.
   - Nothing on the URL, with caps only at `PrepareUpload` and a check after
     the upload: the storage still fills up before the check runs.
4. **Default cap on a job's files:**
   - 10 GiB per job (recommended): Buildkite allows 10 GiB per artifact and
     50 GiB per job, while GitLab's 100 MB default is a known source of
     "too large archive" tickets.
   - 1 GiB.
   - No default cap (operator sets one).
5. **An S3-compatible store that may not check checksums:** rely on the
   check after the upload (recommended, already in the proposal), or test
   the store with a probe PUT at startup and refuse to start if it doesn't
   check.

## Decided (2026-11-29)

The user took all five recommendations:

1. A loop that ends drains the server, then exits non-zero.
2. `KILN_SHUTDOWN_TIMEOUT` defaults to 25 s; compose gets `stop_grace_period: 30s`.
3. An upload URL accepts exactly the declared size and SHA-256.
4. A job's file archives are capped at 10 GiB in total by default.
5. S3-compatible stores rely on the after-upload size check; no startup probe.
   The source check since then shows the after-upload check only matters for
   stores that ignore the header: Garage before v1.0.0, and the stores not
   yet checked. Garage ≥ 1.0 and MinIO both reject a mismatched body before
   storing it.

## Built (2026-11-29)

- `ccc99ee` A: shutdown with a deadline.
- `7f5b082` B: a background loop that ends stops the server. With no forge, the two forge loops used to return at once; the server now starts them only with a forge.
- `599440f` C: upload URLs take only the declared content; `KILN_JOB_FILES_LIMIT`; `CompleteJob` size checks.
- `9f6eb13` D: `s3://` tested against Garage (`kiln_server::testing::Garage`). Without the signed checksum header Garage answers 400, not S3's 403.

Leftovers in Linear: KIL-137 (per-org storage quota), KIL-138 (S3 multipart over 5 GB), KIL-139 (a second signal stops at once).
