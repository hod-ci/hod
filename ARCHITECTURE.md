# Kiln — Architecture

Status: **draft v0**; development started 2026-11-18. This covers the decisions that are hard to reverse. Detailed API specs live in `proto/` once they exist. Each major choice gets an ADR in [`docs/adr/`](docs/adr/), and longer designs live in [`docs/design/`](docs/design/).

## Overview

```
                  ┌──────────────────────────────────────────────┐
  Git forge ──────►  kiln-server (control plane, single Go binary)│
  (webhooks)      │                                              │
                  │  ┌──────────┐ ┌───────────┐ ┌─────────────┐  │
  Browser ◄──────►│  │ HTTP/API │ │  Engine   │ │  Log hub    │  │
  (web UI)        │  │ Connect  │ │ scheduler │ │ ingest +    │  │
                  │  │ + SSE    │ │ + state   │ │ fan-out     │  │
  kiln CLI ◄─────►│  └──────────┘ └───────────┘ └─────────────┘  │
                  │  ┌──────────┐ ┌───────────┐ ┌─────────────┐  │
  AI provider ◄───│  │ AI layer │ │ Cache idx │ │ Forge       │  │
  (BYO model)     │  │          │ │           │ │ adapters    │  │
                  │  └──────────┘ └───────────┘ └─────────────┘  │
                  └──────┬──────────────────┬────────────────────┘
                         │                  │
                ┌────────▼──────┐   ┌───────▼────────────┐
                │ Postgres /    │   │ Object storage     │
                │ SQLite        │   │ (S3/MinIO/R2/disk) │
                │ state, index  │   │ logs, artifacts,   │
                └───────────────┘   │ cache blobs        │
                                    └───────▲────────────┘
                         ▲ pull jobs        │ upload / download
                         │ (outbound only)  │ (presigned URLs)
                  ┌──────┴──────────────────┴──┐
                  │ kiln-runner (N instances)  │
                  │  executor: container       │
                  │  (later: microVM, k8s pod) │
                  └────────────────────────────┘
```

## Components

### kiln-server (control plane)
One Go binary. Every subsystem runs in-process so a single node works with no other services. Subsystems talk through interfaces, so they can be split out later.

- **API.** ConnectRPC (gRPC-compatible plus JSON over HTTP) for the CLI, runners and UI. Server-Sent Events for live UI updates.
- **Engine.** Turns a trigger into a Run, plans Jobs from the pipeline IR, schedules them onto runners, and drives the state machine. All state transitions are transactional writes to the database. The database is the source of truth and there is no in-memory-only state.
- **Log hub.** Receives log chunks from runners, fans them out to live viewers, and flushes them to object storage.
- **Forge adapters.** GitHub first (GitHub App), Gitea second, GitLab later. They handle webhooks in, commit statuses and checks out, and short-lived clone tokens.
- **Cache index.** Maps step cache keys to stored outputs.
- **AI layer.** Failure triage, migration and an MCP server. It is optional and has no effect on correctness when disabled.

### kiln-runner (agent)
- Connects **outbound** to the server. It needs no inbound ports, so it works behind NAT and firewalls.
- Registers with labels (`linux`, `amd64`, `gpu`, `large`, …) and pulls jobs that match. Runners belong to **pools** declared in the org config repo; each pool declares its executor, so pipelines choose runners by `runs-on` labels and never name an executor.
- Runs each step through an **Executor** interface:
  - `container`: Docker or containerd (v0). Linux containers, and Windows containers on Windows hosts (later)
  - `kubernetes`: one pod per job (v1)
  - `microvm`: Firecracker (later, for untrusted PR builds)
  - `vm`: macOS VMs via Tart, with VM images pulled from OCI registries (later, for macOS)
  - `host`: runs directly on the machine with a per-job sandboxed tool prefix (later; fallback for macOS and Windows machines without images)
- Streams logs and step events back to the server. Uploads artifacts and cache blobs straight to object storage using presigned URLs.
- Stateless: a runner can be killed at any time. A lost runner's jobs are detected by lease expiry and requeued.

### kiln CLI
- `kiln run`: compiles and runs a pipeline locally with the same executor and IR (no server needed).
- `kiln logs -f`, `kiln rerun --failed`, `kiln debug <step>`, `kiln migrate <file>`.
- Talks to the server over the same public API as the UI.

### Web UI
- React + TanStack Router/Query, Vite. It is embedded into the server binary at build time.
- Only uses the public API, so there are no private endpoints.

## Core data model

```
Org ─┬─ Project (one repo) ─┬─ Pipeline (definition, versioned by commit)
     │                      └─ Run ─── Job ─── Step
     │                              │          └─ LogStream → LogChunks (object storage)
     │                              └─ Artifact
     ├─ Runner (labels, last_seen, lease)
     ├─ Secret / Identity binding (OIDC)
     └─ Member / Role
CacheEntry (key → blob, global within an org, scoped per project by default)
```

| Entity | Key fields |
|---|---|
| **Run** | id, project, number, trigger (push/pr/manual/schedule/api), commit sha, ref, actor, status, timestamps, pipeline_ir (snapshot) |
| **Job** | id, run, name, needs[], runs_on labels, status, attempt, runner_id, lease_expires_at |
| **Step** | id, job, index, name, cache_key, cache_hit, status, exit_code, timestamps |
| **Runner** | id, name, labels, version, status, last_heartbeat |
| **CacheEntry** | key (sha256), project, blob_ref, size, created_at, last_hit_at |

Each Run stores a **snapshot of the pipeline IR** it executed, so reruns and audits reproduce the run exactly.

## State machines

**Job** (Runs and Steps follow the same shape):

```
            ┌──────────── cancel ────────────┐
            │                                ▼
 pending ─► queued ─► assigned ─► running ─► succeeded
   │  (deps     │  (runner   │  (runner  ├─► failed
   │   met)     │   leased)  │   ack)    ├─► cancelled
   │            │            │           └─► timed_out
   │            ◄── lease expires / runner lost (attempt++) ──┘
   └─► skipped (dependency failed or condition false)
```

Rules:
- Only the engine changes state, and every transition is a single DB transaction with an optimistic version check.
- Runners hold a **lease** on a job and renew it with heartbeats. An expired lease requeues the job up to `max_attempts`.
- A Run's status is derived from its Jobs and is never set directly.

## Pipeline definition and IR

Both input formats compile to one **pipeline IR**: a typed DAG of jobs and steps with explicit inputs, outputs, environment, image, and conditions. Scheduling, caching, the UI's DAG, AI reasoning, migration and policy checks all work on the IR, never on source formats.

```
 .kiln/pipeline.yaml ──┐
                       ├──► IR (protobuf, versioned) ──► engine / cache / UI / AI
 TypeScript SDK (v1) ──┘
```

Kiln does not read GitHub Actions workflows or run GitHub actions. Conditions and computed values are CEL expressions, type-checked against the IR's protobuf types when the pipeline compiles. The full format design (CEL, `runs-on` and runner pools, core primitives, first-party components, data-only shorthands) is in [docs/design/pipeline-format.md](docs/design/pipeline-format.md).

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
      - run: go build -o dist/kiln ./cmd/server
        outputs: [dist/]
```

## Caching

- A step's cache key is `sha256(image digest + command + env (non-secret) + hashed declared inputs + upstream output keys)`.
- On a hit, the step is skipped and its declared outputs are restored from object storage. The UI shows it as cached.
- Caching is opt-in per step in v0 (`cache:`) and inferred where safe later.
- Secrets are never part of a key, and steps that read secrets are not cached by default.

## Logs

- Runners send log lines in chunks (about 64 KB or 500 ms, whichever comes first), each with a sequence number.
- The log hub appends chunks to a hot buffer and pushes them to SSE subscribers. Completed streams are flushed to object storage as compressed segments.
- Lines are stored with timestamps and ANSI codes intact. Secrets are masked on the runner before they are sent.
- Every line has a stable address (`run/job/step#L142`) for deep links and AI citations.

## Runner protocol

- ConnectRPC over HTTP/2, initiated by the runner.
- `Register` → `PollJob` (long poll, label-matched) → `StreamEvents` (step status + logs, bidirectional for cancellation) → `CompleteJob`.
- Runners authenticate with a registration token exchanged for a short-lived runner credential.
- Each job gets a **job token** scoped to that job (to fetch the source, upload artifacts and request OIDC tokens). It expires when the job ends.

## Security model

- **Identity:** OIDC SSO for humans and roles per org and project (RBAC). Policy checks come in v1. The language is open: OPA, Cedar, or CEL so users write conditions and policies in one language (see [docs/design/pipeline-format.md](docs/design/pipeline-format.md), open questions).
- **Secrets:** OIDC federation first. Each job receives a signed token (`iss=kiln`, with project, ref and pipeline claims) that it can exchange with AWS, GCP, Azure or Vault. Static secrets are encrypted at rest (envelope encryption) and injected only into jobs that declare them.
- **Untrusted code:** pull requests from forks run without secrets by default, on separately labelled runners. Using microVMs for these is the long-term answer.
- **Supply chain (v1):** SLSA provenance for every artifact, signed with Sigstore (keyless) or a configured key, plus SBOM generation for images.
- **Audit log:** every human, API and AI action is recorded.

## AI layer

- **Provider interface:** Anthropic, OpenAI-compatible APIs, Ollama and vLLM. Configured per org and can be fully disabled.
- **Triage pipeline:** on a failed job, collect the failing step's log tail, matching error lines, the diff since the last green run, history of this step and test, and the pipeline IR. The model returns structured output (cause, evidence line refs, suggested patch, confidence). Results are stored and shown above the logs.
- **Guardrails:** read-only by default. Actions such as opening a PR or rerunning require an explicit click and go to the audit log. Accept and reject rates are tracked per org to measure quality.
- **MCP server:** exposes runs, logs, triage results, and actions to trigger or rerun, using the caller's permissions.
- No AI result ever changes the outcome of a run.

## Observability

- Each Run is exported as an OpenTelemetry trace, with Jobs and Steps as spans.
- The server exposes Prometheus metrics (queue depth, wait time, runner utilization, cache hit rate) and structured JSON logs.
- DORA-style metrics (lead time, change failure rate) are derived from run data in the UI.

## Deployment topologies

| Mode | Components | Use |
|---|---|---|
| **Single node** | `kiln-server` + SQLite + local disk + a local runner | Evaluation, small teams. `docker run` and go. |
| **Production** | 2+ servers behind a load balancer, Postgres, S3-compatible store, runner fleet | Most teams. |
| **Kubernetes** | Helm chart, kubernetes executor with autoscaled runners | Larger fleets. |

To run multiple servers, scheduling uses DB-level locking (`SELECT … FOR UPDATE SKIP LOCKED`) and live log fan-out goes through Postgres `LISTEN/NOTIFY` (NATS later if needed). There is no extra infrastructure in the default setup.

## Tech stack

| Concern | Choice |
|---|---|
| Language | Go 1.27 (server, runner, CLI) |
| RPC | ConnectRPC (`connect-go`, `connect-es`) over protobuf |
| Schema tooling | Buf CLI with local plugins (no Buf Schema Registry); CI runs `buf lint`, `buf format`, `buf breaking` |
| Validation | protovalidate (rules written in CEL) |
| Expressions | CEL (`cel-go`) |
| TypeScript types | protobuf-es (`@bufbuild/protobuf`) for the SDK and UI |
| DB | Postgres / SQLite, `sqlc` for queries, `goose` for migrations |
| Object storage | S3 API (MinIO for dev), local disk driver |
| Containers | Docker Engine API in v0, containerd later |
| UI | React, TanStack Router + Query, Vite, Tailwind |
| Sandboxed extensions (later) | WASM via `wazero` |
| Telemetry | OpenTelemetry SDK, Prometheus |

## Repository layout

```
cmd/
  kiln-server/
  kiln-runner/
  kiln/                # CLI
internal/
  api/                 # Connect handlers
  engine/              # scheduler + state machines
  store/               # sqlc queries, migrations
  pipeline/            # IR, YAML parser, validation
  executor/            # container (k8s, microvm later)
  logs/                # log hub, segment storage
  cache/
  forge/               # github, gitea
  ai/
proto/                 # kiln/v1 API + runner protocol (buf.yaml, buf.gen.yaml at repo root)
gen/                   # generated Go code, committed; regenerate with `just gen`
tools/                 # go.mod pinning dev tools (buf, protoc plugins); run via `go tool -modfile=tools/go.mod`
web/                   # UI
docs/
  design/              # living design docs, one per area
  adr/                 # numbered decision records (mutable during MVP)
  research/            # dated evidence (prior art)
  examples/            # example pipelines
```

## Milestones

1. **Walking skeleton:** GitHub webhook → Run → runner executes container steps → live logs in the UI. SQLite and local disk only.
2. **Dogfood (v0.1):** Kiln builds itself. Adds the CLI with `kiln run` locally and commit statuses.
3. **Differentiators:** step caching, AI failure triage, first-party setup and auth components in `kiln-components`.
4. **Production (v0.5):** Postgres, S3, auth/RBAC, OIDC secrets, multiple servers.
5. **v1.0:** Kubernetes executor + Helm, SLSA/Sigstore, test analytics, MCP server, policies.

## Open questions

- Should cache scope be per project or shared within an org with poisoning protection?
- Pipeline-format questions (event schema, cache correctness, PR trust model, dynamic pipelines) are tracked in [docs/design/pipeline-format.md](docs/design/pipeline-format.md).

Resolved (2026-11-18): the IR is protobuf, because CEL type-checks against proto types. There is no GitHub Actions compatibility and no workflow converter.
- How should forks' PRs be isolated before microVMs are ready?
