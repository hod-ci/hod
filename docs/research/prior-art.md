# Prior Art: How Existing CI Engines Are Built

Research for Kiln's architecture: a snapshot as of November 2026. These projects keep moving, so a claim here holds for the commit listed, not necessarily for the project today.

Each project below was shallow-cloned and read at the commit listed. I read source code and in-repo design docs and did not run anything. Where a claim comes from code, the file is named.

| Project | Language | Commit read | Date |
|---|---|---|---|
| Jenkins core + Remoting + Pipeline (workflow-cps) | Java | `15a63e4`, `6e5377b`, `0c787bc` | 2026-11 |
| Woodpecker CI | Go | `69721e2` | 2026-11-17 |
| Buildkite Agent (control plane is closed source) | Go | `c6fd8ac` | 2026-11-17 |
| GitLab Runner (server side is in the GitLab monorepo, not read) | Go | `728a5d1` | 2026-11-18 |
| GitHub Actions Runner (service is closed source) | C# | `7afce9e` | 2026-11-17 |
| Concourse | Go | `a541626` | 2026-11-16 |
| Tekton Pipelines | Go | `99f3638` | 2026-11-17 |
| Argo Workflows | Go | `8c331db` | 2026-11-17 |
| Semaphore CE | Elixir + Go + Ruby | `982867b` | 2026-11-17 |
| Dagger | Go | `856a3da` | 2026-11-17 |

---

## Summary

1. **Every successful design is "central state + pull-based agents."** No serious modern system has the server open connections to agents. Concourse comes closest, and it needs an SSH reverse tunnel to do it.
2. **The job state machine lives in the database, not in memory.** Even Semaphore, which is written in Elixir, drives jobs with workers that poll Postgres and move rows from one state to the next, plus a watcher that rescues stuck rows. The language's in-memory fault tolerance is not what keeps it reliable. This confirms a Postgres state machine for Kiln, whatever the implementation language.
3. **In-memory queues are the scaling ceiling.** Woodpecker's queue and pub/sub are in memory, which effectively limits it to one active server. Jenkins keeps its queue in memory and in `queue.xml` on disk. Both show the limit Kiln's queue in Postgres avoids.
4. **Logs always use two paths.** A fast, lossy live stream for people watching, plus a durable, complete log in object storage. GitHub drops live lines under pressure. GitLab and Semaphore buffer in Redis and archive to S3/GCS. Concourse stores logs in Postgres, which bloats the database.
5. **Agents are "dumb but robust."** They retry with backoff, send heartbeats, mask secrets before sending anything, and split a long-lived listener from a separate process per job.
6. **Security converges on per-job, short-lived credentials.** GitHub encrypts each job message with the runner's public key and uses tokens that live only as long as the job. Buildkite signs pipelines so agents can verify jobs. Tekton supports signed tasks and SPIRE identities.
7. **Kubernetes as the database hits limits.** Argo has to compress workflow status and fall back to SQL once it passes etcd's 1 MB object limit. Tekton's logs disappear with the pod. Kubernetes should be an executor, not our state store.
8. **The AI race has started.** Semaphore ships an MCP server (in Go) with tools for jobs, pipelines and test results. Dagger has LLM agent primitives in its core. Kiln's AI story needs to be deeper than "we have an MCP server."

---

## Comparison

| | State store | Agent ↔ server | Dispatch | Live logs | Durable logs | Multiple servers |
|---|---|---|---|---|---|---|
| **Jenkins** | XML files in `JENKINS_HOME` plus memory | Remoting: Java serialization RPC plus remote class loading | Server push via in-memory `Queue` | Remoting stream | Files on controller disk | No (single controller) |
| **Woodpecker** | SQL (SQLite/Postgres/MySQL) | gRPC, agent-initiated | Agent `Next()` pull from **in-memory** FIFO | In-memory pub/sub | DB rows or files | Limited (memory queue) |
| **Buildkite** | Postgres (Rails, closed) | HTTPS REST, agent-initiated | Agent ping loop, now with a streaming ping | Chunk upload with sequence and offset | Server-side storage | Yes (SaaS) |
| **GitLab** | Postgres (Rails) | HTTPS REST, agent-initiated | `POST /jobs/request` long poll via a "last update" token | `PATCH /jobs/:id/trace` with `Content-Range` | Redis chunks, then object storage | Yes |
| **GitHub Actions** | Closed service | HTTPS long poll on a broker | Encrypted job message per runner | Web console lines every 250–500 ms, dropped above 1024 queued | Separate log file upload | Yes (SaaS) |
| **Concourse** | Postgres | SSH reverse tunnel (TSA); ATC pushes via Garden API | Server push with a placement strategy | Postgres + `LISTEN/NOTIFY` | Postgres (per-pipeline tables) | Yes (advisory locks) |
| **Tekton** | Kubernetes CRDs (etcd) | None: the controller creates pods | Reconcile loop | `kubectl logs` | Lost with the pod unless Tekton Results is used | Leader election |
| **Argo** | CRDs, offloaded to SQL when large | None: pods | Reconcile loop with a work queue | Pod logs | Optional archive to an artifact repository | Leader election |
| **Semaphore** | Postgres (per service) + RabbitMQ | HTTPS "sync" endpoint (agent reports state, hub replies with an action) | Database-polling workers | Redis (`loghub2`) | GCS/S3 | Yes |
| **Dagger** | In-memory cache with disk checkpoints | Client ↔ engine session (GraphQL) | Lazy content-addressed graph evaluation | OpenTelemetry spans | OpenTelemetry backend | Not a CI server |

---

## Per-project notes

### Jenkins: what to avoid, and one good idea

**Architecture.** A single Java controller holds everything. `hudson.model.Queue` is an in-memory structure with stages (`waitingList → blockedProjects ↔ buildables → pending → left`), guarded by a `ReentrantLock` and re-evaluated by a periodic `maintain()` loop. It is saved to `queue.xml` with XStream. Builds, jobs and configuration are XML files under `JENKINS_HOME`. Plugins load into the same JVM.

**Agents (Remoting).** A bidirectional RPC channel built on **Java object serialization with remote class loading**: the controller sends a serialized `Callable` and the agent downloads the classes it needs (`remoting/docs/class-loading.md`). Their own docs describe this as "in stark contrast to … gRPC." It's powerful, but it's a long-standing source of security vulnerabilities, version coupling and fragility.

**Pipeline (workflow-cps).** Groovy is compiled with a continuation-passing-style transform so that "the complete state of a Pipeline build's program is saved to disk every time an asynchronous operation is performed" (`program.dat`, `CpsFlowExecution.java`). That lets builds survive controller restarts, but it is slow and causes the familiar `@NonCPS` and serialization limitations.

- **Steal:** the goal of durable pipelines. A run must survive a server restart.
- **Avoid:** in-memory queues, file-based state, plugins in the same process, a custom serialization RPC, and making the pipeline language itself serializable. Get durability from the **database state machine** instead of serializing program state.

### Woodpecker: our stack, smaller

**Layout** (`docs/docs/92-development/05-architecture.md`): `server/`, `agent/`, `cli/`, a shared `pipeline/` engine (parse → compile → run), and `rpc/`. This is close to our proposed layout.

**Protocol** (`rpc/proto/woodpecker.proto`): a single gRPC service with `Next`, `Init`, `Wait`, `Done`, `Extend`, `Update`, `Log`, `RegisterAgent` and `ReportHealth`, with JWT auth from a separate `WoodpeckerAuth` service. `Extend` is the **lease renewal**: the queue gives each task a deadline (`server/queue/fifo.go`, `defaultTaskTimeout = 3 × TaskRenewInterval`) and resubmits expired tasks.

**Queue.** `NewMemoryQueue` is a FIFO with dependency tracking and label filters, wrapped by `persistentQueue`, which reloads tasks from the store on startup (`server/queue/persistent.go`). Pub/sub for the UI is also in memory (`server/pubsub/memory`). The HA docs only mention sharing the JWT secret between replicas. The memory queue is the real limit.

**Backends:** `docker`, `kubernetes` and `local` behind one interface (`pipeline/backend`). The CLI's `exec` command runs pipelines locally with the same engine.

- **Steal:** a shared engine package used by agent, CLI and server; a small RPC surface; `Extend` leases; local execution through the same backend interface.
- **Avoid:** the in-memory queue and pub/sub. Ours must be database-backed from day one.

### Buildkite Agent: the best agent design

**Concurrency** (`docs/agent-start.md`): an `AgentPool` manages N `AgentWorker`s. Each worker runs a **heartbeat** goroutine and a more frequent **ping** goroutine; ping is how it discovers work. A newer **streaming ping** (`agent/agent_worker_streaming.go`) keeps a long-lived connection, falling back to polling with "fuzzed exponential backoff."

**JobRunner** runs separate goroutines for processing log chunks, uploading chunks, streaming header times, **checking for cancellation**, and completion.

**Logs:** chunks carry `Sequence`, `Offset` and `Size` (`api/chunks.go`), so uploads can be retried and reordered safely. There's a bounded worker queue and a failed-chunk counter (`agent/log_streamer.go`).

**Security:** **signed pipelines**, where agents verify a job's signature before running it (`agent/verify_job.go`, `go-pipeline/signature`). Also secret redaction (`internal/redact`), OIDC tokens (`api/oidc.go`), and a **local Job API** over a Unix socket so job steps can talk to their agent safely (`jobapi/`).

**Dynamic pipelines:** `pipeline_uploader.go` lets a running step upload more pipeline steps. This is how Buildkite supports monorepos and generated pipelines.

- **Steal:** nearly all of it. Heartbeat and ping split, streaming with fallback to polling, chunks with sequence and offset, a cancellation-check goroutine, signed jobs, the local job socket, and dynamic pipeline upload.

### GitLab Runner: the best log protocol

**Protocol** (`network/gitlab.go`): REST against `/api/v4`. `RequestJob` is a long poll. The server returns an `X-GitLab-Last-Update` token that the runner sends back, so the server only answers when something changed. `UpdateJob` reports state, and `PatchTrace` sends **incremental log bytes with `Content-Range`**.

**Server-controlled log frequency:** responses include a `RemoteUpdateInterval` (`network/gitlab.go`, around line 795) that changes how often the runner sends logs. The server can speed up updates when someone is watching and slow them down otherwise.

**Executors:** shell, Docker, Kubernetes, SSH, VirtualBox, Parallels and custom, plus autoscalers (`executors/docker/autoscaler`, the "fleeting" plugin system in `docs/fleet_scaling`). A **helper image** handles git, artifacts and cache inside the job's container.

- **Steal:** byte-range log patches, server-controlled update intervals, the long poll with a change token, the helper-image pattern, and pluggable autoscaling.

### GitHub Actions Runner: process isolation and job security

**Two processes** (`src/Runner.Listener`, `src/Runner.Worker`): a long-lived **Listener** long-polls a broker (`BrokerMessageListener.cs`), and a fresh **Worker process per job** receives the job message over IPC. A crashed or compromised job can't take down the listener.

**Auth** (`docs/design/auth.md`): at registration the runner creates an RSA key pair and the service stores the public key. **Job messages are encrypted with the runner's public key**. The per-job OAuth token lasts as long as the job (plus 10 minutes), is never written to disk, and is registered as a secret so it is removed from logs.

**Logs** (`src/Runner.Common/JobServerQueue.cs`): three queues. **Live web console lines** are sent every 250–500 ms and **dropped once more than 1024 are queued** (lossy on purpose). A **timeline** of step status records is sent every 500 ms. **Full log files** are uploaded every second (durable).

**Extensibility:** `docs/adrs/1751-runner-job-hooks.md` (scripts before and after jobs) and `1891-container-hooks.md`, where a user-supplied program handles all container operations over stdin. That is how the Kubernetes mode works without the runner knowing about Kubernetes.

- **Steal:** listener and per-job worker split, job payloads encrypted to the runner's key, tokens scoped to a job's lifetime, separating the lossy live stream from durable logs from the step timeline, and container hooks as the extension point for executors.

### Concourse: horizontal scaling with Postgres, but complex

**Components:** the **ATC** (API, scheduler, UI) scales horizontally. Background components (scheduler, `lidar` resource checker, `gc` collectors) run on one ATC at a time using **Postgres advisory locks** (`atc/db/lock/lock.go`, `atc/component/coordinator.go`). It uses Postgres `LISTEN/NOTIFY` (`atc/db/open.go`).

**Workers** register through the **TSA**, an SSH server. Workers open a reverse tunnel, so they don't need to be reachable, and the ATC then **pushes** container operations to them over the tunnel (Garden API for containers, Baggageclaim for volumes and caches).

**Logs:** build events are stored in Postgres in per-pipeline tables (`pipeline_build_events_<id>`).

**GC:** dedicated collectors for builds, logs, containers, volumes, caches and workers (`atc/gc/`), including log retention.

**Model:** everything is a *resource* with check, get and put operations, and versions flow through pipelines.

- **Steal:** advisory-lock coordination so background loops run on one server (exactly our multi-server plan), explicit GC collectors for each resource type, and log retention policies.
- **Avoid:** pushing work through tunnels (pull is simpler), and storing logs in Postgres (it bloats the database).

### Tekton: Kubernetes-native step execution

**Model:** `Task`, `TaskRun`, `Pipeline` and `PipelineRun` are CRDs, and each kind has a reconciler (`pkg/reconciler/`).

**Step ordering** (`docs/developers/taskruns.md`): each TaskRun is **one pod with one container per step**. Tekton replaces each container's entrypoint with its own `entrypoint` binary, which waits for a `wait_file`, runs the user command, then writes a `post_file`. Exit codes are written to `/tekton/steps/<step>/exitCode`. This lets steps run in sequence inside one pod with different images.

**Logs** live in the pod, so durability needs the separate Tekton Results project.

**HA:** controller replicas with leader election (`docs/enabling-ha.md`).

**Security:** trusted (signed) resources, SPIRE workload identity, hermetic builds.

- **Steal:** the entrypoint-wrapper trick for our Kubernetes executor, and signed task definitions.
- **Avoid:** Kubernetes as the system of record.

### Argo Workflows: limits of etcd as a database

**Two deployments:** a Workflow Controller (reconciler with a work queue) and an Argo Server (API and React UI) (`docs/architecture.md`).

**Pods:** each step is a pod with `init` (fetch artifacts), `main` (user image, wrapped by `argoexec`) and `wait` (save outputs) containers. A newer beta drops the init container.

**Limits:** "resources must be under 1MB." Large workflow status is compressed, then offloaded to Postgres or MySQL (`docs/offloading-large-workflows.md`). Finished workflows can be archived to SQL (`docs/workflow-archive.md`).

**Features worth noting:** memoization (step caching by key), synchronization (mutexes and semaphores across workflows), and executor plugins.

- **Steal:** memoization semantics, cross-run mutexes and semaphores (for example, only one deploy to prod at a time), and the init/main/wait container pattern.
- **Lesson:** you end up needing a real database anyway, so start with one.

### Semaphore CE: the closest competitor, and a surprising finding

**Services** (`ls semaphore/`): about 30 services. Most domain services are **Elixir** (`zebra` jobs, `plumber` pipelines, `guard` auth, `secrethub`, `projecthub`, `notifications` and more). Infrastructure services are **Go** (`loghub2` logs, `self_hosted_hub` agents, `artifacthub`, `public-api-gateway`, `mcp_server`). GitHub integration is **Ruby** (`github_hooks`). Services communicate over gRPC and RabbitMQ.

**How Elixir is actually used:** `zebra/DOCUMENTATION.md` says the job orchestrator's workers "rely on `DbWorker` to **poll the legacy database**." In `plumber/looper` there's an `STM` ("State Transition Manager") that runs periodic workers which pick rows in one state and move them to the next inside a transaction. **`Beholder`** "periodically scans [the] table searching for items stuck in scheduling," moves them back and increments a recovery counter; after too many attempts the item is failed. **This is a database-driven state machine, the same design we planned for Kiln.** Elixir provides supervision around it, but the reliability comes from the database.

**Agent protocol** (`self_hosted_hub/docs/sync_protocol.md`): a **single sync endpoint**. The agent POSTs its state (`waiting-for-jobs`, `running-job`, `finished-job`) and the hub replies with an action (`continue`, `run-job`, `wait-for-jobs`). It's simple, idempotent, and puts the hub in charge.

**Logs** (`loghub2`): live logs in **Redis**, archived to **GCS or S3**.

**AI:** a Go **MCP server** with tools for `jobs`, `pipelines`, `workflows`, `testresults`, `artifacts`, `projects` and `organizations` (`mcp_server/pkg/tools`). It also has audit and authorization layers.

- **Steal:** the state-transition-manager plus stuck-item watcher pattern (with a recovery counter), the single sync endpoint, and MCP tools with authorization and audit built in.
- **Competitive note:** Semaphore is complex to self-host (about 30 services, RabbitMQ, Redis, Keycloak, Helm). **"One binary, five-minute setup" is a real advantage over it.**

### Dagger: the engine model for caching and local runs

**Engine:** a GraphQL API (DagQL) over its own fork of BuildKit (`internal/buildkit`) and containerd. SDKs in 8 languages are generated from the schema.

**Caching** (`internal-docs/cachebasics.md`, `egraph.md`): every call has a **semantic identity**. The cache deduplicates repeated operations and tracks exact dependencies as a graph. Results are **lazy**: an object shell is returned immediately and the heavy work happens once, on first use, shared between callers (`lazy_evaluation.md`). The cache lives in memory, with disk checkpoints only at startup and shutdown (`cache_persistence.md`).

**Observability:** every operation emits OpenTelemetry spans, shown in a live terminal UI.

**Direction:** `core/agent*.go` adds LLM agent primitives to the engine. Dagger now pitches itself as an "AI sandbox" too.

- **Steal:** identity based on content and call, lazy shared evaluation, the OpenTelemetry-first design, and SDKs generated from one schema (our pipeline IR in protobuf can play the same role).
- **Build-on option:** Dagger could become Kiln's execution and caching engine. That would save months, but it ties our core to a fast-moving project that is also becoming a competitor.

---

## Cross-cutting patterns → Kiln decisions

| Topic | What the field does | Kiln decision |
|---|---|---|
| **Dispatch** | Pull everywhere; long poll (GitLab, GitHub), streaming ping with fallback (Buildkite), single sync endpoint (Semaphore) | **Semaphore-style sync** (agent reports state, server returns action). Since decided: unary long polls, no stream (runner-protocol.md) |
| **Leases** | `Extend` (Woodpecker), heartbeats (Buildkite), stuck-item watcher (Semaphore) | Job lease + heartbeat + a **watcher with a recovery counter**, then a final `lost` state |
| **State** | Database state machines (Semaphore, Concourse); in-memory state is the failure mode (Jenkins, Woodpecker) | Postgres rows for each state change, worked by state-transition loops; no in-memory queue |
| **Multiple servers** | Postgres advisory locks (Concourse); leader election (Kubernetes systems) | **Advisory locks** for background loops, `SKIP LOCKED` for dispatch |
| **Live logs** | Lossy stream (GitHub), Redis buffer (GitLab, Semaphore) | Lossy live fan-out; **no Redis by default** (in-memory per server plus `LISTEN/NOTIFY`), with Redis or NATS optional at scale |
| **Durable logs** | Object storage (GitLab, Semaphore); Postgres is a mistake (Concourse) | Chunks with **sequence + offset** (Buildkite) sent to object storage; server-controlled update interval (GitLab) |
| **Step status** | Separate "timeline" stream (GitHub) | Step events are a separate channel from log bytes |
| **Agent process model** | Listener + per-job worker process (GitHub) | `kiln runner` supervisor + one child process per job |
| **Executors** | Pluggable backends (Woodpecker, GitLab); container hooks (GitHub); entrypoint wrapper (Tekton) | Executor interface (docker, kubernetes, microVM); Kubernetes via the **Tekton entrypoint trick**; container hooks for custom executors |
| **Job security** | Encrypted job payloads (GitHub), signed pipelines (Buildkite), job-scoped tokens (all) | All three: runner key pair, job payloads encrypted to it, pipeline IR signed, tokens that expire with the job |
| **Caching** | Memoization (Argo), content-addressed lazy graph (Dagger) | Step cache keyed by content (as planned); consider a **REAPI-compatible** cache store later |
| **Extensibility** | Same-process plugins (Jenkins, avoid); hooks (GitHub, Buildkite); dynamic pipeline upload (Buildkite) | Hooks + sandboxed extensions + **dynamic pipeline upload** for monorepos |
| **Concurrency control** | Mutexes and semaphores across runs (Argo) | `concurrency:` groups, for example one prod deploy at a time |
| **Garbage collection** | One collector per resource type (Concourse) | GC loops for logs, artifacts, cache and runners, with retention policies |
| **AI / MCP** | Semaphore MCP server; Dagger LLM agents | MCP is table stakes. Differentiate with **grounded triage** (cited evidence, confidence, fix verified in a sandbox) and **local models** |
| **Ease of self-hosting** | Semaphore: ~30 services plus RabbitMQ, Redis, Keycloak | **One binary + SQLite → Postgres + S3**. Since decided: Postgres only, run with Compose (ADR-0008) |

## Proposed changes to `ARCHITECTURE.md`

1. Runner protocol: change to a **sync-style protocol** (agent sends state, server returns action) with streaming plus polling fallback. Since decided: unary long polls, no stream (runner-protocol.md).
2. Add a **stuck-job watcher with a recovery counter** to the engine.
3. Logs: chunks with **sequence + offset**, a **server-controlled flush interval**, and a lossy live path kept separate from durable storage.
4. Runner: a **supervisor + child process per job**. Job payloads **encrypted to the runner's key**. Pipelines **signed**.
5. Kubernetes executor: **entrypoint wrapper** for step ordering inside one pod.
6. Engine: **concurrency groups**, **dynamic pipeline upload** and **GC collectors** become explicit features.
7. Open question: **build on Dagger's engine or write our own executor?** Decide with a short trial. Since decided: our own executors (`kiln-executor`: the `docker` CLI and the host).
