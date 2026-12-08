# Hod — Architecture

This covers the decisions that are hard to reverse. Detailed API specs live in `proto/` (IR and runner protocol) and `api/openapi.json` (the public REST API). Each major choice gets an ADR in [`design/adr/`](design/adr/), and longer designs live in [`design/`](design/).

## Overview

```
                  ┌──────────────────────────────────────────────┐
  Git forge ──────►  hod-server (control plane, one Rust binary) │
  (webhooks)      │                                              │
                  │  ┌──────────┐ ┌───────────┐ ┌─────────────┐  │
  Browser ◄──────►│  │ HTTP/API │ │  Engine   │ │  Log hub    │  │
  (web UI)        │  │ REST     │ │ scheduler │ │ ingest +    │  │
                  │  │ + SSE    │ │ + state   │ │ fan-out     │  │
  hod CLI ◄──────►│  └──────────┘ └───────────┘ └─────────────┘  │
                  │  ┌──────────┐ ┌───────────┐ ┌─────────────┐  │
  AI provider ◄───│  │ AI layer │ │ Cache idx │ │ Forge       │  │
  (BYO model)     │  │          │ │           │ │ adapters    │  │
                  │  └──────────┘ └───────────┘ └─────────────┘  │
                  └──────┬──────────────────┬────────────────────┘
                         │                  │
                ┌────────▼──────┐   ┌───────▼────────────┐
                │ Postgres      │   │ Object storage     │
                │               │   │ (S3/GCS/Azure/disk)│
                │ state, index  │   │ logs, artifacts,   │
                └───────────────┘   │ cache blobs        │
                                    └───────▲────────────┘
                         ▲ pull jobs        │ upload / download
                         │ (outbound only)  │ (signed URLs)
                  ┌──────┴──────────────────┴──┐
                  │ hod-runner (N instances)   │
                  │  executor: container       │
                  │  (later: microVM, k8s pod) │
                  └────────────────────────────┘
```

## Components

### hod-server (control plane)
One Rust binary. Every subsystem runs in-process so a single node works with no other services. Subsystems talk through interfaces, so they can be split out later.

- **API.** REST and JSON for the CLI, UI and scripts ([design/rest-api.md](design/rest-api.md)), with an OpenAPI document generated from the code. ConnectRPC for runners (protobuf, unary). Server-Sent Events for live UI updates.
- **Engine.** Turns a trigger into a Run, plans Jobs from the pipeline IR, schedules them onto runners, and drives the state machine. All state transitions are transactional writes to the database. The database is the source of truth and there is no in-memory-only state.
- **Log hub.** Receives log chunks from runners, fans them out to live viewers, and flushes them to object storage.
- **Forge adapters** (`hod-forge`, [design/forges.md](design/forges.md)). Forgejo first (the dev forge, testable offline: [design/testing.md](design/testing.md)), then GitHub as a GitHub App with check runs ([ADR-0015](design/adr/0015-github-app.md)), then GitLab, with Bitbucket to come, all behind one adapter interface. A server can have several at once. They handle webhooks in, and commit statuses and check runs out. Runners clone through the server's git proxy, so forge credentials stay on the server ([ADR-0014](design/adr/0014-git-through-the-server.md)).
- **Cache index.** Maps step cache keys to stored files.
- **AI layer** (not built yet, milestone 3). Failure triage, migration and an MCP server. It is optional and has no effect on correctness when disabled.

### hod-runner (agent)
A binary of its own, which people start with `hod runner start` ([ADR-0007](design/adr/0007-rust.md)); it runs jobs with the same engine and executors as `hod local run`. Each server hands out the runner builds of its version, so `hod runner start` installs the matching one.

- Connects **outbound** to the server. It needs no inbound ports, so it works behind NAT and firewalls.
- Registers with labels (`linux`, `amd64`, `gpu`, `large`, …) and pulls jobs that match. Today a runner's pool comes from its registration token (`--pool`), and a job runs in a container when it has an `image:` and on the host otherwise. Later, **pools** are declared in the org config repo and each pool declares its executor, so pipelines choose runners by `runs-on` labels and never name an executor.
- Runs each step through an **Executor** interface:
  - `container`: the `docker` CLI (built). Linux containers, and Windows containers on Windows hosts (later)
  - `kubernetes`: one pod per job (v1)
  - `microvm`: Firecracker (later, for untrusted PR builds)
  - `vm`: macOS VMs via Tart, with VM images pulled from OCI registries (later, for macOS)
  - `host`: runs directly on the machine (built), for jobs with no `image:` and for machines without images, such as macOS; a per-job sandboxed tool prefix comes later
- Streams logs and step events back to the server. Uploads job files and cache blobs straight to blob storage, using short-lived URLs from the server ([ADR-0009](design/adr/0009-blob-storage.md)).
- An async supervisor does all network calls; each job runs in a child process with the synchronous engine, no network access and no credentials ([ADR-0010](design/adr/0010-sync-engine-async-edges.md)).
- Cancels its own jobs when it can't renew their leases, so a cut-off runner and a requeued job never run at once. Ephemeral runners take one job and exit.
- Stateless: a runner can be killed at any time. A lost runner's jobs are detected by lease expiry and requeued (except deploy and concurrency-group jobs once started, which end as an `error` unless the pipeline opts in). Details: [design/runner-protocol.md](design/runner-protocol.md).

### hod CLI
- `hod local run`: compiles and runs a pipeline locally with the same engine, executor and IR (no server needed); see [design/execution.md](design/execution.md).
- Server commands: `hod login` (a personal token through the browser), `hod token`, `hod run` (list, view, trigger, rerun, cancel), `hod logs -f`, `hod watch`, `hod view`, `hod runner start`, `hod project`, `hod schedule`, `hod secret`, `hod github`, `hod webhook`, with `-o table|json|yaml` ([design/cli.md](design/cli.md), [reference](docs/content/reference/cli.md)).
- Planned: `hod debug <step>` and `hod migrate <file>`.
- Talks to the server over the same public API as the UI.

### Web UI (app shell, run page, run lists and ⌘K built)
- React 19 with TanStack Router, Query and DB, Tailwind v4, Base UI and TanStack Table, built with Vite and embedded into the server binary at build time ([design/ui.md](design/ui.md), [research](design/research/ui.md)).
- Rendered in the browser. The server puts a run page's data (for signed-in requests) and generic link-preview tags into the page; there's no JavaScript server.
- The run page: the job graph (React Flow, Hod's own layout), the job's steps, and a log viewer that draws the server's log rows with a small DOM body of its own, exact row heights, live rows, Find on the server and a minimap ([design/logs.md](design/logs.md), section 8).
- Only uses the public API, so there are no private endpoints. Endpoints are marked stable or experimental, so new UI features can start before their API settles.
- Signs in with an `HttpOnly` session cookie; `hod ui` opens the browser signed in through a one-time code ([design/rest-api.md](design/rest-api.md), section 7). `ui/` is AGPL-3.0-only, and Rust builds without the `ui` feature need no Node.
- Live updates are SSE events that hint at changes, ordered by row versions, with a refetch after every reconnect. There is no sync engine or change log ([design/ui.md](design/ui.md)). The stream is built (`GET /orgs/{org}/events`, [design/rest-api.md](design/rest-api.md), section 6): a trigger announces changed runs on `hod_runs`, and each server sends the rows whose version grew. Event, log and rows streams end when access in their org changes or their session ends (`hod_access`), and the client reconnects.

## Core data model

```
Org ─┬─ Project (one repo) ─┬─ Pipeline (definition, versioned by commit)
     │                      ├─ Run ─── Job (one per matrix instance) ─┬─ Step ─── LogStream → LogChunks
     │                      │                                         ├─ Service (own log)
     │                      │                                         ├─ Files (`files:`, blobs)
     │                      │                                         └─ Outputs (typed, in Postgres)
     │                      ├─ Schedule (cron on the server, starts Runs)
     │                      └─ Secret (project scope)
     ├─ Runner (labels, last_seen, lease)
     ├─ Secret (org scope)
     ├─ OIDC issuer (one per org, for `identity:`)
     ├─ Member (org role, project roles; design/auth.md)
     └─ AuditEvent
User (server-wide) ── Identity (issuer, subject)
CacheEntry (key → blob, scoped by org, project and ref; see runner-protocol.md §8)
```

Every table carries `org_id`, and every query filters by it ([ADR-0011](design/adr/0011-multi-org.md)).

| Entity | Key fields |
|---|---|
| **Run** | id, project, number, trigger (push/pr/manual/schedule/api), commit sha, ref, actor, status, timestamps, pipeline_ir (snapshot) |
| **Job** | id, run, name, needs[], runs_on labels, status, attempt, runner_id, lease_expires_at |
| **Step** | id, job, index, name, cache_key, cache_hit, status, exit_code, timestamps |
| **Runner** | id, name, labels, version, status, last_heartbeat |
| **CacheEntry** | org, project, scope (ref), key (sha256), kind (step or dependency), family, blob_key, size, sha256, created_at, last_used_at |

Each Run stores a **snapshot of the pipeline IR** it executed, so reruns and audits reproduce the run exactly.

## State machines

**Job**: a `status` says where it is; once `ended`, a `result` says how and a `reason_code` why:

```
            ┌────────── cancel (not yet with a runner) ──────────────────┐
            │                                                            ▼
 pending ─► queued ─► assigned ─► running ──────────────────────────► ended: success
   │  (deps     ▲  (runner   │  (runner  │                                   failure   (the pipeline's fault)
   │   met)     │   leased)  │   ack)    │                                   error     (infrastructure's fault)
   │            │            │           └─ cancel ─► canceling ─────►        cancelled
   │            └── runner lost: free if it never started, else ──┘           skipped
   │                counted, up to max_attempts started                       timed_out (a timeout)
   └─► ended: skipped (dependency failed or condition false)
```

Rules:
- Only the engine changes state, and every transition is a single DB transaction (details: [design/server-state.md](design/server-state.md)).
- Runners hold a **lease** on a job and renew it with heartbeats. An expired lease requeues the job, for free when it never started, and up to `max_attempts` started attempts otherwise; other retries come only from the pipeline's `retry:` rules ([pipeline-format.md](design/pipeline-format.md), section 13). Every attempt keeps its own record.
- A Run's status (`queued`, `running`, `canceling`, `ended`) and result are derived from its Jobs and never set directly. Rerunning a run's failed jobs starts its next attempt; jobs that succeeded keep their results and files.

## Pipeline definition and IR

Both input formats compile to one **pipeline IR**: a typed DAG of jobs and steps with explicit inputs, outputs, environment, image, and conditions. Scheduling, caching, the UI's DAG, AI reasoning, migration and policy checks all work on the IR, never on source formats.

```
 .hod/pipeline.yaml ──┐
                       ├──► IR (protobuf, versioned) ──► engine / cache / UI / AI
 TypeScript SDK (v1) ──┘
```

Hod does not read GitHub Actions workflows or run GitHub actions. Conditions and computed values are CEL expressions, type-checked against the IR's protobuf types when the pipeline compiles. The full format design (CEL, `runs-on` and runner pools, core primitives, first-party components, data-only shorthands) is in [design/pipeline-format.md](design/pipeline-format.md).

v0 format (minimal YAML, maps one-to-one onto the IR):

```yaml
version: 0
on: [push, pull_request]
jobs:
  test:
    image: golang:1.23
    steps:
      - run: go test ./...
        cache:
          inputs: [go.sum, "**/*.go"]
  build:
    needs: [test]
    image: golang:1.23
    steps:
      - run: go build -o dist/hod ./cmd/server
        files: [dist/]
```

## Caching

- A step's cache key is a SHA-256 over what it runs on (image ID, or the host's OS and architecture), its script and `dir`, the user's `env:`, its declared files, the files its `cache.inputs` match, and the files it received from the jobs it needs ([design/execution.md](design/execution.md), section 6).
- On a hit, the step is skipped and its declared files are restored from object storage. The job API shows it as `cached`.
- Entries are shared by every runner, in scopes by ref, picked by the server: pull requests never write the default branch's scope, and tag runs use no cache ([design/runner-protocol.md](design/runner-protocol.md), section 8).
- Step caching is opt-in per step (`cache.inputs`). Job-level `cache:` is the dependency cache: it restores folders such as cargo's registry, and never skips work.
- Secrets are never part of a key, and steps granted secrets or `identity:` are never cached.

## Logs

- Runners send log lines in chunks (about 64 KB or 500 ms, whichever comes first), each with a sequence number.
- The log hub writes chunks to a Postgres table as they arrive, so a running job's log survives a server restart, and pushes them to SSE subscribers per job. When an attempt ends, its chunks are joined into one blob in object storage and deleted from the table.
- Chunks are raw bytes with ANSI codes intact, and each carries the time it was sent. Secrets are masked on the runner before they are sent.
- **Rows** ([design/logs.md](design/logs.md)): as each batch is stored, the log hub runs it through a terminal model (`hod-log`, on Alacritty's `vte` parser) in the same transaction, so every line gets a number that never changes (`run/job/step#L142`) for deep links and AI citations, and the UI, API and agents read the same rows. Progress bars and redraws collapse into their final state, programs' `::group::` and `::error::` workflow commands make groups and marks, and Hod's own messages are flagged. Rows are stored as compressed segments in Postgres while the attempt runs, then in one rows blob per log; `…/rows`, `…/rows/stream`, `…/groups`, `…/rows/search` and `…/rows/overview` serve them. The raw bytes stay, for `hod logs`. A log past `HOD_LOG_LIMIT` (100 MiB) fails its job with `log_limit`.

## Runner protocol

Full design: [design/runner-protocol.md](design/runner-protocol.md); messages in `proto/hod/runner/v1/runner.proto`.

- ConnectRPC, initiated by the runner, unary calls only (they work through any proxy and are safe to retry).
- `RegisterRunner` → a `Sync` loop: the runner reports its state and the server returns actions (run a job, cancel a job, stop). `Sync` long-polls for work and renews job leases. `PushJobEvents` sends step events and log chunks with sequence numbers, and its reply can cancel the job. `CompleteJob` ends it.
- Runners register with a registration token and an Ed25519 public key, then get 1 h access tokens by signing assertions with their key ([ADR-0013](design/adr/0013-runner-identity-and-job-tokens.md)).
- Each job gets a **job token** scoped to that job (to fetch the source through the server, upload artifacts and request OIDC tokens). It expires when the job ends. Steps that push back get a push token limited to the refs they were granted.
- Job files (`files:`) and step-cache blobs go straight to object storage through presigned URLs. Typed `outputs:` travel in `CompleteJob` and are kept in Postgres.

## Security model

- **Identity** ([design/auth.md](design/auth.md), [ADR-0020](design/adr/0020-users-and-roles.md); roles, public projects and the audit log built 2026-11-30 as phase A1, sign-in as A2, personal tokens, `hod login` and step-up as A3, and the UI pages, invite links and the audit log's filters as A4 on 2026-12-02): people sign in through OIDC providers or Hod's GitHub App, never with a Hod password, and are keyed on `(issuer, subject)`. Org roles (`owner`, `member`, `viewer`) and project roles (`manage`, `run`, `read`) decide access, optionally mapped from identity-provider groups by a CEL rule per org. Personal `hod_pat_` tokens are scoped to one org, capped at a role, and expire; `hod login` gets one through the browser. Changes to secrets, runners and members from a browser need a sign-in under 10 minutes old. Projects can be made public. Owners add people with invite links (Hod keeps no user directory for them to search), and the API tells the UI each caller's role (`my_role`), so pages hide or disable what a role can't do. The admin token from the server's config acts on every org, as the break-glass server admin (KIL-46). Custom roles and policies come later, with Cedar behind the same `authorize()` if needed.
- **Secrets** ([design/secrets.md](design/secrets.md)): static secrets are encrypted in the server with a key per value ([ADR-0018](design/adr/0018-secrets-storage.md)), released only to steps granted them and to runs their CEL rule allows, delivered as files, and masked on the runner. Steps granted `identity:` get a short-lived signed token from their org's issuer (`sub` with names and stable IDs, [ADR-0019](design/adr/0019-oidc-issuer.md)) that they can exchange with AWS, GCP, Azure or Vault. The job, not the step, is the isolation boundary.
- **Untrusted code:** pull requests from forks don't run yet: every forge adapter ignores them, because they need an approval step Hod doesn't have. The plan is that they run without secrets, on separately labelled runners. Using microVMs for these is the long-term answer, and a must before Hod runs other people's jobs on its own machines (hosted runners, [ADR-0011](design/adr/0011-multi-org.md#self-hosted-and-saas)).
- **Supply chain (v1):** SLSA provenance for every artifact, signed with Sigstore (keyless) or a configured key, plus SBOM generation for images.
- **Audit log** (planned): every human, API and AI action is recorded. Today only secret and OIDC token releases are recorded (`secret_releases`, `identity_releases`).

## AI layer

Not built yet (milestone 3).

- **Provider interface:** Anthropic, OpenAI-compatible APIs, Ollama and vLLM. Configured per org and can be fully disabled.
- **Triage pipeline:** on a failed job, collect the failing step's log tail, matching error lines, the diff since the last green run, history of this step and test, and the pipeline IR. The model returns structured output (cause, evidence line refs, suggested patch, confidence). Results are stored and shown above the logs.
- **Guardrails:** read-only by default. Actions such as opening a PR or rerunning require an explicit click and go to the audit log. Accept and reject rates are tracked per org to measure quality.
- **MCP server:** exposes runs, logs, triage results, and actions to trigger or rerun, using the caller's permissions.
- No AI result ever changes the outcome of a run.

## Observability

Not built yet. Today the server writes structured logs through `tracing`.

- Each Run is exported as an OpenTelemetry trace, with Jobs and Steps as spans.
- The server exposes Prometheus metrics (queue depth, wait time, runner utilization, cache hit rate) and structured JSON logs.
- DORA-style metrics (lead time, change failure rate) are derived from run data in the UI.

## Deployment topologies

| Mode | Components | Use |
|---|---|---|
| **Single node** | `compose.yaml`: `hod-server` + Postgres + local disk + a `hod-runner` | Evaluation, small teams. `docker compose up` and go. |
| **Production** | 2+ servers behind a load balancer, Postgres, S3-compatible store, runner fleet | Most teams. |
| **Kubernetes** | Helm chart, kubernetes executor with autoscaled runners | Larger fleets. |

To run multiple servers, scheduling uses DB-level locking (`SELECT … FOR UPDATE SKIP LOCKED`). Log chunks already wait in a Postgres table; fan-out across servers (milestone 4) is planned as a batched `NOTIFY` wake-up per job, never a `NOTIFY` per chunk (NATS later if needed). Until then, a stream whose job's runner talks to another server checks the table every second. There is no extra infrastructure in the default setup.

## Tech stack

| Concern | Choice |
|---|---|
| Language | Rust, one Cargo workspace; `tokio` in the server and the runner supervisor, threads in the engine ([ADR-0010](design/adr/0010-sync-engine-async-edges.md)); three binaries: `hod-server`, `hod` (CLI) and `hod-runner`. Go only as a build tool ([ADR-0007](design/adr/0007-rust.md)) |
| Public API | REST/JSON on axum; OpenAPI from `utoipa`; RFC 9457 errors; `oasdiff` for breaking changes |
| Runner RPC | ConnectRPC (`connectrpc`) over protobuf; protobuf in Rust via `buffa` |
| Schema tooling | Buf CLI with local plugins (no Buf Schema Registry), pinned in `tools/go.mod`; CI runs `buf lint`, `buf format`, `buf breaking` |
| Validation | In Rust: the compiler for the IR, the server for what runners send; no protovalidate ([ADR-0001](design/adr/0001-protobuf-ir.md)) |
| Expressions | CEL: cel-go's checker compiled to WebAssembly, run in `wasmtime`, for type checks and cost estimates; `cel` (cel-rust) for evaluation ([ADR-0002](design/adr/0002-cel-expressions.md)) |
| Pipeline YAML | `yaml-rust2` parser events, for line and column in every diagnostic |
| TypeScript types | protobuf-es (`@bufbuild/protobuf`) for the SDK; the UI's API types are generated from the OpenAPI document |
| DB | Postgres 18+, always external (Compose for single node); `sqlx` (compile-time checked queries, migrations) ([ADR-0008](design/adr/0008-postgres.md)) |
| Blob storage | `object_store`: local disk, S3 and S3-compatible (R2, Ceph, SeaweedFS), GCS, Azure Blob; runners use only HTTP to signed URLs ([ADR-0009](design/adr/0009-blob-storage.md)) |
| Containers | `docker` CLI (honours Docker contexts and rootless setups); the Engine API via `bollard` or containerd later; `kube` for the Kubernetes executor |
| Git | gitoxide (`gix`) through `hod-git`: the CLI, server, runner and engine never run a git binary, and the server image is distroless |
| UI | React 19 + React Compiler, TanStack Router, Query, DB, Table and Virtual, Base UI, Tailwind v4, React Flow (with Hod's own layout), Vite, pnpm, Biome, Playwright ([design/ui.md](design/ui.md), section 2) |
| Sandboxed extensions (later) | WASM via `wasmtime`, the runtime that already runs the CEL checker |
| Telemetry | `tracing` today; OpenTelemetry (`opentelemetry` crates) and Prometheus later |

## Repository layout

```
Cargo.toml             # workspace
crates/
  hod-server/          # binary
  hod/                 # CLI binary; `hod runner start` hands over to hod-runner
  hod-runner/          # runner binary: supervisor and job process
  hod-proto/           # the IR's code, generated from proto/hod/v1 (buffa), committed
  hod-runner-proto/    # the runner protocol's code, from proto/hod/runner (buffa + connect-rust), committed
  hod-api/             # REST API types (serde, utoipa), shared by the server and CLI
  hod-engine/          # runs pipelines: job DAG, workspaces, files, step cache, run events
  hod-store/           # sqlx queries, migrations
  hod-client-ip/       # the client's IP behind trusted proxies (X-Forwarded-For, one-address headers)
  hod-log/             # the log hub's terminal model: raw output → numbered rows, groups, marks (vte)
  hod-cel/             # CEL: cel-go checker in wasmtime, cel-rust evaluation, proto → CEL values
  hod-pipeline/        # YAML → IR compiler, expression checks, evaluation, `hod plan`
  hod-executor/        # where steps run: docker, host (k8s, microvm later)
  hod-forge/           # forges: Forgejo, GitHub, GitLab (Bitbucket later)
  hod-tls/             # every HTTP client's TLS: aws-lc-rs, the system's roots (else Mozilla's), reqwest builders
  hod-git/             # git through gitoxide (gix): fetch, checkout, file lists, the CLI's checkout; no git binary
celcheck/              # Go: cel-go's checker, compiled to celcheck.wasm (ADR-0002)
proto/                 # hod/v1 IR, event and step events; hod/runner the runner protocol (buf.yaml, buf.gen*.yaml at repo root)
api/openapi.json       # the REST API's contract, generated (`just openapi`)
.sqlx/                 # sqlx's offline query cache, committed (`just sqlx-prepare`)
.hod/pipeline.yaml     # Hod's own pipeline
dev/                   # the dev Forgejo (`dev/forgejo.sh`) and the test services
fuzz/                  # cargo-fuzz targets
tools/                 # go.mod pinning buf (run through `go tool`); `just tools` installs the pinned protoc plugins into tools/rust/
docs/
  design/              # living design docs, one per area
  reference/           # command references, generated (`just cli-docs`)
  adr/                 # numbered decision records (mutable during MVP)
  research/            # dated evidence (prior art)
  examples/            # example pipelines
```

## Milestones

1. **Walking skeleton** (done 2026-11-22): Hod builds itself on its own server on every push to a local Forgejo: the server fetches and compiles the pipeline, `hod-runner` executes it, `hod logs -f` follows it, the commit gets a status, and the server's step cache skips unchanged steps. One org, one admin token, Postgres via Compose and local disk only. No web UI. Phases: [design/walking-skeleton.md](design/walking-skeleton.md).
2. **v0.1:** hardening (fault tests, expiring credentials, job tokens, TLS; done 2026-11-22), the durable log hub (done 2026-11-23), the GitHub App (done 2026-11-23), and `hod` in early users' hands (built 2026-11-23; the first release waits). `hod local run` already builds Hod locally (2026-11-19).

   **Then the pipeline engine** (chosen 2026-11-24, from what the CI-migration research found every project needs): build matrices (done 2026-11-24: [pipeline-format.md](design/pipeline-format.md), section 11, with `fail_fast`, `max_parallel` and one status per run), then concurrency groups and cancelling superseded runs (done 2026-11-24: [pipeline-format.md](design/pipeline-format.md), section 12, org-wide groups, pull requests superseded by default), timeouts, retries and allowed failures (done 2026-11-24: section 13, `timeout:`, Buildkite-style `retry:` rules, `allow_failure:`), service containers (done 2026-11-24: section 14, one network namespace per job, a log per service), schedules (done 2026-11-25: [scheduling.md](design/scheduling.md), on the server rather than in the pipeline, [ADR-0017](design/adr/0017-schedules-live-on-the-server.md)), and typed job outputs (done 2026-11-25: section 15, `outputs:` with four types, written to `$HOD_OUTPUTS`, read as `jobs.<job>.outputs.<name>`; file paths became `files:`).
3. **Differentiators:** AI failure triage, first-party setup and auth components in `hod-components` (KIL-96), and the secrets those components need. Secrets are done (2026-11-25 to 2026-11-27, six phases: [design/secrets.md](design/secrets.md), [ADR-0018](design/adr/0018-secrets-storage.md), [ADR-0019](design/adr/0019-oidc-issuer.md)): per-step grants and local secrets in `hod local run`, masking, encrypted storage on the server, release rules in CEL, and OIDC identity, moved up from milestone 4. Components are done (2026-11-27 to 2026-11-29, three phases: [design/components.md](design/components.md)): the contract and local components, then publishing and trust with the first-party set, then templates and an egress guard. **The web UI is next** ([design/ui.md](design/ui.md), [design/logs.md](design/logs.md)): run and job events, log rows, the app shell, the run page, then run lists and ⌘K. Triage follows, shown above the logs on the run page.
4. **Production (v0.5):** auth/RBAC (KIL-46, designed 2026-11-30 in [design/auth.md](design/auth.md)), KMS backends for the secrets key, multiple servers (including live logs across servers), S3 in production.
5. **v1.0:** Kubernetes executor + Helm, SLSA/Sigstore, test analytics, MCP server, policies.

## Open questions

- Pipeline-format questions (event schema, cache correctness, PR trust model, dynamic pipelines) are tracked in [design/pipeline-format.md](design/pipeline-format.md).
- How should forks' PRs be isolated before microVMs are ready? Until then they don't run.
- Live logs across servers (milestone 4): is Postgres enough? The plan is chunks in a table plus a batched wake-up per job. Benchmark it alongside the scheduler before choosing. If it can't keep up, add NATS as an optional service for large installs, never a required one. Redis isn't planned: GitLab's live logs took about 60% of its shared Redis bandwidth and needed a cluster of their own, and Redis's licence has changed twice since 2024 (the open-source fork is Valkey).

Resolved (2026-11-19): step-cache entries are scoped by org, project and ref; pull requests read the default branch's scope but never write it (runner-protocol.md §8).

Resolved (2026-11-18): the IR is protobuf, because CEL type-checks against proto types. There is no GitHub Actions compatibility and no workflow converter.
