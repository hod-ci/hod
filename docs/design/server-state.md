# Server state

What `kiln-server` keeps in Postgres ([ADR-0008](../adr/0008-postgres.md)), the state machines those rows hold, and the transactions that move them. The database is the source of truth: no state lives only in a server's memory, so any server can crash or restart and another can carry on (ARCHITECTURE.md, State machines). The runner's side is in [runner-protocol.md](runner-protocol.md).

## 1. Conventions

- **Every org-data table has `org_id`, first in its primary key and in every index** ([ADR-0011](../adr/0011-multi-org.md)). `kiln-store` functions take an `OrgId` that only the store can create, so a query without an org doesn't compile.
- **IDs are UUIDv7**, made by the server: they sort by creation time, so they index well, and they need no Postgres extension (Postgres 16 has no `uuidv7()`).
- **Timestamps** are `timestamptz`. Durations are milliseconds in `bigint`.
- **Protobuf in the database:** a run's event and pipeline IR are stored as encoded protobuf (`bytea`), the exact bytes the runner receives. Fields we filter or sort on (`sha`, `ref`, job names) are copied into columns.
- **Status columns are `text` with a `CHECK`**, not Postgres enums: adding a state is then a plain migration.
- **Optimistic concurrency:** rows that several servers update have a `version` (runs, jobs) and jobs have a `lease_seq`. An update names the version it read, and an update that matches no row lost a race (section 4).
- **Secrets are stored as SHA-256 hashes** (runner credentials, registration tokens), never in plain text.
- **No logs in the database.** Log chunks go to a hot buffer and then to blob storage ([ADR-0009](../adr/0009-blob-storage.md)); the database only knows where they are.

## 2. Tables

| Table | Key | Holds |
|---|---|---|
| `orgs` | `id` | `name` (unique) |
| `projects` | `(org_id, id)` | `name` (unique per org), `repo_url` (unique per org), `default_branch`, `next_run_number` |
| `runs` | `(org_id, id)` | `project_id`, `number` (unique per project), `status`, `trigger`, `sha`, `ref`, `event` (protobuf), `pipeline_ir` (protobuf), `created_at`, `started_at`, `finished_at`, `cancelled_at`, `version` |
| `jobs` | `(org_id, id)` | `run_id`, `name` (unique per run), `needs[]`, `runs_on[]`, `capabilities[]`, `status`, `result`, `reason`, `attempt`, `max_attempts`, `retry_running`, `runner_id`, `lease_seq`, `lease_expires_at`, `queued_at`, `started_at`, `finished_at`, `version` |
| `steps` | `(org_id, job_id, attempt, idx)` | `name`, `outcome`, `exit_code`, `reason`, `started_at`, `duration_ms`, `log_offset` (where the step starts in the job's log, Phase 4) |
| `job_outputs` | `(org_id, job_id, blob_key)` | `size`, `sha256` |
| `runners` | `(org_id, id)` | `pool`, `name`, `labels[]`, `capabilities[]`, `os`, `arch`, `version`, `slots`, `ephemeral`, `status`, `credential_hash`, `credential_expires_at`, `last_seen_at` |
| `registration_tokens` | `(org_id, id)` | `pool`, `token_hash` (unique), `one_time`, `expires_at`, `used_at` |
| `cache_entries` | `(org_id, project_id, scope, key)` | `blob_key`, `size`, `created_at`, `last_hit_at` |
| `server_keys` | `name` | `secret`: server-wide keys, such as the one that signs blob URLs. Not org data. |

Indexes beyond the keys:
- `jobs (org_id, queued_at) WHERE status = 'queued'`: dispatch reads the oldest queued jobs. A partial index stays small, because queued jobs are few compared with finished ones.
- `jobs (lease_expires_at) WHERE status IN ('assigned', 'running')`: for the lease watcher.
- `jobs (org_id, run_id)` and `runs (org_id, project_id, number DESC)`: for run pages and the CLI.

## 3. State machines

**Job**, the unit of scheduling:

```
 pending ──(needs done, if: true)──► queued ──(Sync claims it)──► assigned ──(runner mentions it)──► running
    │                                  ▲ │                           │                                  │
    │                                  │ └── cancel ─► cancelled     │ reply lost / lease expired       ├─► succeeded
    └─(a need failed, if: false)─► skipped                           │ before running: requeue          ├─► failed
                                       └─────────────────────────────┘                                  ├─► cancelled
                                       (lease expired while running, retry_running and attempts left)   └─► lost
```

- `pending`: waiting for the jobs it needs.
- `queued`: ready to run; dispatch can claim it.
- `assigned`: claimed by a runner with a lease, not yet confirmed.
- `running`: the runner has reported it (`Sync` or `PushJobEvents`).
- Terminal: `succeeded`, `failed`, `cancelled`, `skipped`, `lost`.
- Requeueing increments `attempt`. A job past `max_attempts`, or a running job with `retry_running = false` (deploy and concurrency-group jobs), ends as `lost` when its lease expires.

**Run**, derived from its jobs, never set directly:
- `queued` while no job has started;
- `running` once any job is `assigned` or later;
- when every job is terminal: `succeeded` if all succeeded or were skipped, `cancelled` if the run was cancelled (`cancelled_at` is set), otherwise `failed`.

**Runner**:
- `online` after `RegisterRunner`;
- `draining` after `stop` (no new jobs);
- `gone` when it deregisters, its ephemeral job ends, or it hasn't synced for a long time.

## 4. Transactions

Every transition is one transaction, and two servers racing on the same row can't both win.

- **Plan a run** (Phase 3): take the run's number from its project (`UPDATE projects SET next_run_number = next_run_number + 1`, which also serializes concurrent triggers), insert the run and all its jobs as `pending`, then advance it. One transaction, so a run is never half-created. Projects are found by repository URL, and created on the first trigger.
- **Advance a run** (`kiln-server/src/scheduler.rs`, Phase 3):
  - lock the run's row (`SELECT … FOR UPDATE`), so changes to one run's jobs are decided one at a time;
  - decide each `pending` job whose needs are all terminal with `kiln_pipeline::decide_job`, the rules `kiln run` uses: queue it, skip it, or fail it (an `if:` that doesn't evaluate). Repeat until nothing changes, so skips cascade;
  - in a cancelled run, cancel `pending` and `queued` jobs instead;
  - recompute the run's status.

  There is no background loop: advancing runs in the same transaction as whatever changed a job (planning, cancelling, a job's completion), so no change is missed.
- **Cancel a run** (Phase 3): set `cancelled_at`, then advance. `assigned` and `running` jobs are left to their runners, which Phase 4 tells to stop.
- **Lock order.** Every transaction that changes a job's status locks the job's run first, then the job, as `advance` does. Two transactions then never wait on each other in a cycle. Renewing a lease and recording steps touch only the job's own rows and take no run lock.
- **Dispatch** (`Sync`, Phase 4; `scheduler::dispatch`):
  - read the oldest queued jobs whose `runs-on` labels and capabilities the runner covers (`runs_on <@ $labels AND capabilities <@ $caps`), without locking them;
  - for each candidate, in its own transaction: lock its run with `FOR UPDATE SKIP LOCKED`, moving on to the next candidate if another transaction holds it; then `UPDATE jobs SET status = 'assigned', runner_id, lease_seq = lease_seq + 1, attempt = attempt + 1, lease_expires_at = now() + $ttl WHERE … AND status = 'queued'`, which matches nothing if another server took the job first; then advance the run (it is `running` from its first assignment).

  Several servers can dispatch at once without blocking each other or handing out the same job. A single `UPDATE … WHERE id = (SELECT … FOR UPDATE SKIP LOCKED)` would be one statement, but it locks the job before its run, the opposite of `advance`, and can deadlock against a concurrent cancel.
- **Wake-ups:** a transaction that queues a job runs `pg_notify('kiln_jobs', <org ID>)`, which Postgres delivers at commit and drops on rollback. Each server `LISTEN`s and wakes the long polls it holds for that org.
- **Renew a lease** (`Sync`): `UPDATE jobs SET lease_expires_at = … WHERE org_id = … AND id = … AND runner_id = … AND lease_seq = …`.
- **Report and complete** (`PushJobEvents`, `CompleteJob`): every update carries the `lease_seq` from the assignment, so a stale runner's write matches no row and is refused with `FAILED_PRECONDITION`. This is the fencing from runner-protocol.md §5.
- **Lease watcher:**
  - a background loop on one server at a time, guarded by `pg_try_advisory_xact_lock` in a transaction held for the sweep, so the lock goes when a dying server's connection does;
  - for each expired lease: lock the run, then requeue the job or end it as `lost`, but only if the lease is still the one that expired (`… AND lease_seq = $seq`), so a sweep racing a `CompleteJob` changes nothing.
- **Migrations:** sqlx's Postgres migrator takes an advisory lock, so servers starting together apply migrations once.

## 5. Not yet

- Retention: deleting old runs, jobs and their blobs (garbage-collection loops).
- Fair dispatch between projects (today: oldest queued job first).
- Row-level security as a second guard for `org_id`.
- Partitioning `steps` and `jobs` by time, if they grow large.
- Fetching pipelines (Phase 3 shells out to `git`; `kiln-server/src/git.rs`):
  - only public repositories: credentials arrive with the forge integrations (milestone 2), and URLs with credentials in them are refused;
  - `https` URLs can still reach hosts on the server's own network. That is acceptable while only the admin can trigger runs; later, forge webhooks name the repository, and admins can restrict hosts;
  - the server doesn't check that the commit is on the ref it is run for.
