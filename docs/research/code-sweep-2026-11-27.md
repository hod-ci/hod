# Code sweep, 2026-11-27

A critical review of the whole workspace at `f7c2ca4`. It concentrates on the
security- and lifecycle-sensitive paths (auth, webhooks, blobs, secrets,
leases, the docker executor, server startup and shutdown). Not every file was
read. Findings 1–3 are fixed (2026-11-29); 4 and 5 are in Linear (KIL-59, KIL-46). Findings 1–5 are
real problems; 6–8 are habits that will cost more the longer they stay.

Line numbers are as of `f7c2ca4`.

---

## 1. Background loops can die without anyone noticing

**Done 2026-11-29** (`7f5b082`): the loops and the TLS reload task run in a named `JoinSet`; one that ends stops the server (drain, then a non-zero exit naming it). See [server-hardening.md](server-hardening.md).

**Where:** `crates/kiln-server/src/lib.rs:355-366` (`serve`), `AbortOnDrop` at `lib.rs:329`, `ready` at `lib.rs:337`.

`serve` starts nine long-running tasks:

```
listen, runners::watch_leases, forges::process_deliveries,
forges::send_statuses, cache::collect, logs::archive,
concurrency::admit_loop, schedules::tick_loop, schedules::fire_loop
```

Their `JoinHandle`s are kept only in `AbortOnDrop`, so they get aborted when
`serve` returns. Nothing polls them. If one of them panics (an `expect`, an
out-of-bounds index, a panic deep in a dependency) or returns, tokio records
the outcome in a handle nobody reads.

**What happens:** that subsystem stops for the rest of the process's life,
while everything else carries on:

- `schedules::*` dies, and schedules stop firing.
- `watch_leases` dies, and jobs on dead runners are never requeued.
- `process_deliveries` dies, and webhooks are accepted (stored as `pending`)
  but never turned into runs.
- `send_statuses` dies, and forges never see commit statuses.
- `listen` dies, and long polls and loops only wake on their own timers.

`/readyz` only pings the database, so the orchestrator sees a healthy server.
The only trace is a panic message in the log.

**Fix:**

- Put the loops in a `tokio::task::JoinSet` and `select!` on it next to the
  HTTP server. Kiln has no supervisor tree, so the simplest correct policy is
  that any loop ending (panic or return) ends the process with a non-zero
  exit code. Kubernetes, systemd and compose then restart it. Every loop
  already resumes from the database, so a restart loses nothing.
- Alternatively, restart only the failed loop with backoff, and expose a
  "loops healthy" flag that `/readyz` checks. That's more code and more
  states, so restarting the process is recommended.
- Test: a loop that panics on a test hook makes `serve` return an error.

---

## 2. Shutdown without TLS has no deadline

**Done 2026-11-29** (`ccc99ee`): one serve path through axum-server, `KILN_SHUTDOWN_TIMEOUT` (25 s), and log streams and long polls end as shutdown starts. See [server-hardening.md](server-hardening.md).

**Where:** `crates/kiln-server/src/lib.rs:367-370` (plain HTTP) vs `lib.rs:374-383` (TLS).

The TLS path calls `graceful_shutdown(Some(30s))`. The plain path calls
`axum::serve(...).with_graceful_shutdown(shutdown)`, which has no deadline:
after the signal it stops accepting connections and then waits for **every**
in-flight request to finish.

Requests that stay open for a long time:

- `GET …/log/stream` (`log_stream.rs`): SSE with a 15 s keep-alive, open
  until the job ends. A `kiln logs -f` on a 2-hour job keeps it open for 2
  hours.
- Runner long polls on the Connect service.
- Large blob downloads.

**What happens:** on a SIGTERM (a deploy, or `docker stop`), the server stops
accepting new connections but doesn't exit. The orchestrator SIGKILLs it after
its grace period (30 s on Kubernetes, 10 s on `docker stop`), so the clean
exit never happens. Tests that use the plain path and keep a stream open hang
too.

Behind a TLS-terminating proxy (the common way to deploy), the plain path is
the one in use.

**Fix:**

- Give the plain path the same 30 s deadline. `axum::serve` has no built-in
  deadline, so wrap it: `tokio::select!` on the serve future and on
  `shutdown` followed by `sleep(30s)`, or serve both paths through
  `axum_server` with a `Handle`.
- Also end SSE streams when shutdown starts. A `CancellationToken` (or a
  `watch` channel) on `App` that `Follower::run` selects on lets the stream
  close cleanly, and `kiln logs -f` reconnects to another server from its
  offset.
- Make the deadline a setting (`KILN_SHUTDOWN_TIMEOUT`), defaulting to 30 s.

---

## 3. Blob uploads have no size limit

**Done 2026-11-29** (`599440f`, `9f6eb13`): upload URLs accept exactly the declared size and SHA-256 (S3: a signed `x-amz-checksum-sha256`), `KILN_JOB_FILES_LIMIT` (10 GiB), `CompleteJob` checks sizes, and `s3://` is tested against Garage. See [server-hardening.md](server-hardening.md).

**Where:** `crates/kiln-server/src/blobs.rs:268` (`put`), `sign` at `blobs.rs:225`, `url` at `blobs.rs:101`.

`PUT /blobs/{key}` takes the raw `axum::body::Body` and streams it into
object storage. axum's `DefaultBodyLimit` applies to `Bytes`, `String`,
`Json` and similar extractors, **not** to a raw `Body`, so there is no limit
at all. The HMAC covers `method\nkey\nexp`, not a length. Neither the cache
code (`cache.rs`) nor the runner service (`runners.rs`) caps the size of
caches or job outputs.

**What happens:** anyone who holds a signed PUT URL can:

- upload any number of bytes (terabytes, until the disk or bucket is full);
- upload as many times as they like until `exp`, each upload overwriting the
  last.

Who holds those URLs: every registered runner, and anything a runner leaks
them to. With the host executor, job code runs as the runner's user. Runner
registration is meant to be easy, so a runner shouldn't be able to take down
the server's storage.

With `s3://` storage the URLs are S3 presigned PUTs. Those don't cap the size
either unless `Content-Length` is a signed header.

**Fix:**

- Have the runner state the size it will upload, and include it in the
  signature: `method\nkey\nexp\nmax_len`. While streaming, count bytes and
  reject (`413`, and `writer.abort()`) once the count passes `max_len`. For
  S3, sign `Content-Length` as a header.
- Server-side caps: a maximum per cache entry and per job output
  (`KILN_CACHE_MAX_ENTRY`, `KILN_OUTPUT_MAX`), and later a per-org storage
  quota (it fits the SaaS plans in ADR-0011).
- Optional: a URL that can be used only once (the nonce stored on use).
  Overwriting a key with the same data is harmless, so this has low priority.
- Test: a PUT one byte over the signed length fails with 413 and leaves no
  object behind.

---

## 4. Nothing ever deletes runs

**Where:** `crates/kiln-store/src/*` and the migrations.

The store only ever deletes rows from: `cache_entries`, `job_files`,
`job_leases`, `job_output_values`, `job_tokens`, `kiln_pushes`, `log_chunks`,
`oidc_keys`, `registration_tokens`, `runner_access_tokens`,
`runner_assertions`, `schedule_fires`, `schedules`, `secrets`,
`service_log_chunks` and `webhook_deliveries`.

**Never deleted:** `runs`, `jobs`, `job_attempts`, `steps`,
`secret_releases`, `identity_releases`, `commit_statuses`, and the archived
log blobs (`logs/{job}/{attempt}.log`) and output blobs in object storage.

**What happens:** storage grows with every run, forever. A busy repo
(hundreds of runs a day, 10–50 jobs each, MB-sized logs) makes this a real
cost within months. Run lists get slower, and backups and migrations get
slower too. Operators have no supported way to clean up: deleting rows by
hand would hit the cascades or orphan blobs.

**Fix:**

- Add a retention setting: `KILN_RUN_RETENTION_DAYS` server-wide, overridable
  per org (or per project) later. Ended runs older than that are deleted.
- A background loop (supervised, see finding 1) deletes in batches of ended
  runs older than the cutoff: first their blobs (logs, service logs,
  outputs), then the rows. The schema's cascades remove jobs, attempts,
  steps and outputs.
- Decide what happens to the audit rows (`secret_releases`,
  `identity_releases`). They may need longer retention than runs, but they
  reference jobs, so check the FK behaviour first.
- Optional: keep the newest N runs per project no matter how old they are,
  so a quiet project always has its latest run.
- Index: `runs (finished_at) WHERE status = 'ended'`, or similar, for the
  sweep.

---

## 5. Auth is one admin token for everything

**Where:** `crates/kiln-server/src/auth.rs` (the module header still says "For
now only the admin token"), `crates/kiln-server/src/api.rs:236-251` (the
`Admin` extractor).

Every REST route is checked against a single static admin token. It covers
all orgs and every action (trigger, cancel, secrets, schedules, runner
registration tokens).

Problems, most important first:

1. **No tenant boundary.** ADR-0011 plans a single binary that hosts many
   orgs. Today, anyone who has the token has access to every org. This is
   the biggest structural gap between the code and the SaaS strategy, and it
   gets harder to add later, because every handler and test assumes one
   all-powerful caller.
2. **There's only one credential, so it gets shared.** CI scripts, humans
   and the CLI all use the same token, so you can't revoke one user, there's
   no audit trail of who did what, and you can't hand out a read-only token
   (for a dashboard, say).
3. **Auth is opt-in per handler.** A handler is protected only if it takes
   `_: Admin`. A new handler that forgets it is public, and nothing fails.
   The public routes (webhooks, runner downloads, `/healthz`, `/readyz`,
   OIDC discovery and JWKS, `/blobs` with signatures) are scattered across
   modules.
4. **Wrong status code.** An invalid token returns `403`. RFC 6750 §3.1
   says an invalid token is `401` with `WWW-Authenticate: Bearer
   error="invalid_token"`. `403` is for "authenticated, but not allowed".
   Clients that refresh credentials on 401 never try again.

**Fix (in order of cost):**

- Now: return 401 for an invalid token (4).
- Now: deny by default. Apply auth as a router layer on `/api/v1`, with an
  explicit list of public routes, so a forgotten extractor fails safe. A
  test can walk the OpenAPI document and assert that every path not on the
  public list returns 401 without a token.
- Next milestone: tokens in the database (hashed, like `job_tokens` and
  `runner_access_tokens` already are) with an org and a scope (`read`,
  `write`, `admin`), created and revoked via the API or CLI. The static admin
  token stays as a break-glass credential. The `Admin` extractor becomes
  `Caller { org, scopes }`, and `org_id()` in `api.rs` checks that the
  caller may act on the org in the path.
- Later: users and OIDC login for humans. That belongs in its own design
  doc.

---

## 6. Errors are mostly strings

**Done 2026-11-28** (95fc49c..54d23d8): thiserror in the libraries, anyhow in `kiln` and `kiln-runner`, `kiln_api::Chain`, reason code `config`, and the `just lint` ratchet (`.kiln/no-string-errors.sh`). The rules are in CONTRIBUTING.md, "Errors".

**Where:** across the workspace (production code, excluding tests and generated code):

| Pattern | Count |
|---|---|
| `Result<_, String>` signatures | 79 |
| `map_err(\|e\| format!(...))` | 127 |
| `impl std::error::Error for X {}` with no `source()` | 18 |
| `fn source(&self)` implemented | 2 |
| `type Error = Box<dyn std::error::Error + Send + Sync>` | `kiln-server/src/lib.rs:249` |

Examples: `kiln-engine/src/job.rs:470` (`.map_err(|e| e.to_string())?` on
the executor's start), `kiln-runner/src/identity.rs` and `kiln/src/run.rs`
(`format!("{}: {e}", path.display())` everywhere), `kiln-store/src/lib.rs:65-94`
(`Error::Db(sqlx::Error)` with no `source()`).

**Why it matters:**

- **Callers can't tell errors apart.** A `String` can't be matched on. Today
  the API's status mapping works only where someone built an enum by hand
  (`advance::Error`, `AuthError`). Everywhere else you can't make "not
  found" a 404, or "conflict" a retry, without matching on message text.
- **The cause is lost.** With no `source()`, `tracing` and error reporters
  see one line. A `sqlx::Error::Io(ConnectionReset)` becomes "database:
  error communicating with database", with no chain.
- **Strings cross crate boundaries.** `kiln-engine` reduces executor errors
  to strings, so the runner can't tell "image not found" (the user's
  mistake: fail the job) from "Docker daemon unreachable" (the runner's
  fault: requeue the job).
- **Context is written out by hand every time.** Each `format!("{}: {e}",
  path.display())` is fine on its own, but 127 of them drift in wording.

**Fix:**

- Use `thiserror` in the library crates (`kiln-store`, `kiln-engine`,
  `kiln-executor`, `kiln-forge`, `kiln-git`, `kiln-cel`, `kiln-pipeline`).
  `#[from]` / `#[source]` keep the chain.
- For the binaries' top level (`kiln`, `kiln-runner`, `kiln-server` main),
  `anyhow` or a small `Report` type is fine. Don't use it in libraries.
- Start where it pays off most: the executor → engine → runner path, where
  telling a user error from an infrastructure error decides between failing
  the job and requeueing it. Then `kiln-store::Error` (add `source()`, and a `NotFound`
  or `Conflict` variant where the store already knows).
- Lint: a CI grep (or `clippy::disallowed_types`) to stop new
  `Result<_, String>` in library crates.
- Don't migrate everything at once. Move each module when you next touch it,
  and bring the hot path over first.

---

## 7. Some errors that matter are dropped

**Where:** 132 `let _ =` in production code. Most are fine: channel sends to
a receiver that left, cleanup after a failure, `writeln!` to a `String`.
These aren't:

**a. Lost step logs.** **Done 2026-11-28** (`kiln-engine/src/log_file.rs`: a log file that can't be written warns once in the live log).

- `crates/kiln-engine/src/job.rs:468` — `let mut setup_log = fs::File::create(logs.join("00-setup.log")).ok();`
- `crates/kiln-engine/src/job.rs:1003` — the same for each step's `{index:02}.log`
- `crates/kiln-engine/src/services.rs:73` — the same for each service log
- `job.rs:471, 1038, 1085, 1095` and `services.rs:76` — `let _ = writeln!(f, ...)`

If the file can't be created (permissions, a missing directory, ENOSPC), or a
write fails partway (the disk fills during the job), the log quietly stops.
The job still finishes with its real result, so a green job can have an
empty or truncated log, and a red job can be missing the lines that explain
it. With a full disk, the log is also likely to fail on the lines that
matter most: the ones near the end.

Fix: on the first failed create or write, report it once (a `RunEvent`
warning, or a line in the live log stream, which goes over the network and
not to the file), and keep going. At the end of the job, mark the attempt's
log as incomplete (a flag the UI and `kiln logs` can show). Don't fail the
job over it: losing the log shouldn't change the result, but it must be
visible.

**b. Cache "used" stamps.**

- `crates/kiln-engine/src/storage.rs:208` — `fn mark_used(entry) { let _ = fs::write(entry.join("used"), ""); }`

`prune_caches` evicts by the `used` file's mtime. If the write fails (for
example on a read-only or full disk), a cache that's hit on every run looks
unused and is evicted first. That's a slow, puzzling performance regression
rather than a crash. Fix: log a warning (once per entry and process), and
have pruning fall back to the entry's own mtime when `used` is older than it.

**c. Minor, but worth a look while you're there:**

- `crates/kiln-engine/src/job.rs:1213` — `let _ = ctx.storage.cache_put(key, &staged);`
  A failed cache save is reasonably not fatal, but it should be logged. Today
  the next run just misses the cache, and nobody knows why.
- `crates/kiln-api/src/tls.rs:63`, `crates/kiln-git/src/lib.rs:51` —
  `let _ = roots.add(c);` drops native certificates that fail to parse. That's
  the usual practice, but count them and log once at debug level, so "my
  corporate CA isn't trusted" can be diagnosed.

---

## 8. Dependencies are heavy

**Where:** `Cargo.toml` (workspace) and `cargo tree`.

- **The CLI pulls in 510 crates** (`cargo tree -p kiln -e normal`).
- **Two reqwest majors:** `reqwest 0.12` (Kiln) and `reqwest 0.13`
  (`reqwest-gix`, for gix's transport). The workspace comment already says
  "Goes once Kiln is on 0.13 too". That brings in two hyper-util/rustls glue
  trees.
- **Two generations of RustCrypto traits:** `digest 0.10` and `0.11`,
  `block-buffer 0.10` and `0.12`, `crypto-common 0.1` and `0.2`, from `sha2
  0.11` / `hmac 0.13` (Kiln) next to dependencies still on `sha2 0.10`.
- **Two crypto backends:** `ring` (rustls, reqwest, sqlx, GitHub App JWTs)
  and `aws-lc-rs` (secret envelope encryption; also pulled in by
  `object_store`). `aws-lc-sys` is a big C/asm build.
- **Two base64 versions:** `0.22` and `0.23`.
- **wasmtime + Cranelift** in `kiln-cel`, linked into `kiln` (the CLI) and
  `kiln-engine`, only to run cel-go's type checker (ADR-0002). This is the
  biggest single cost: the workspace needs 14 `[profile.dev.package.*]
  opt-level = 2` overrides to keep dev builds bearable, and it makes the CLI
  binary much larger.

**Why it matters:** clean builds and CI time, binary size for the CLI (which
users download), attack surface, and `cargo-deny` / licence review work
growing with every crate.

**Fix (cheapest first):**

1. Move Kiln to reqwest 0.13 and drop `reqwest-gix` as a separate copy.
2. `cargo tree -d -e normal` → bump or patch whatever still pulls in the
   `digest 0.10` tree and `base64 0.22`, where upstream has released.
3. Pick one crypto backend. Either do envelope encryption with `ring`'s
   AEAD (AES-256-GCM is there too) and turn off `object_store`'s aws-lc
   feature if it allows that, or move everything to aws-lc-rs (rustls
   supports both). One is enough.
4. Revisit ADR-0002 now and then: check whether a native Rust CEL checker
   has caught up with cel-go's type checking for Kiln's needs. If it has,
   wasmtime, Cranelift, the Go toolchain at build time and the `celcheck/`
   module all go away. Until then, think about whether the **CLI** needs the
   checker at all (could `kiln run` and `kiln check` ask the server, or use
   an optional feature?), so that only the server pays for it.
5. Add a `cargo-deny` check (`multiple-versions = "warn"`, with an explicit
   skip list) so new duplicates show up in review.

---

## Not covered here (the short list from the chat)

- `kiln-runner/src/supervisor.rs`: 7 futures that aren't `Send` (fine on
  the current runtime, but it ties the supervisor to it).
- Base images are pinned by tag, not digest. `install.sh` verifies against
  `SHA256SUMS` from the same place as the binary (it catches corruption, not
  compromise). CI runs only on Kiln itself: add an outside fallback.
- Tests use a real-time sleep at `kiln-server/tests/it/server.rs:143`
  despite the clock abstraction, and the webhook tests poll on fixed 100 ms
  sleeps.
