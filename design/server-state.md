# Server state

What `hod-server` keeps in Postgres ([ADR-0008](adr/0008-postgres.md)), the state machines those rows hold, and the transactions that move them. The database is the source of truth: no state lives only in a server's memory, so any server can crash or restart and another can carry on (ARCHITECTURE.md, State machines). The runner's side is in [runner-protocol.md](runner-protocol.md).

## 1. Conventions

- **Every org-data table has `org_id`, first in its primary key and in every index** ([ADR-0011](adr/0011-multi-org.md)). The exceptions are the indexes of background loops that look across orgs, such as `jobs_queued_since`, `job_attempts_unarchived`, `schedules_due` and `commit_statuses_unsent`, and of the server-wide tables (`oidc_keys`, `server_keys`, `reason_codes`). `hod-store` functions take an `OrgId` that only the store can create, so a query without an org doesn't compile.
- **IDs are UUIDv7**, made by the server: they sort by creation time, so they index well. ID columns default to Postgres 18's `uuidv7()`, for rows written by hand.
- **Timestamps** are `timestamptz`. Durations are milliseconds in `bigint`.
- **Protobuf in the database:** a run's event and pipeline IR are stored as encoded protobuf (`bytea`), the exact bytes the runner receives. Fields we filter or sort on (`sha`, `ref`, job names) are copied into columns.
- **Status columns are `text` with a `CHECK`**, not Postgres enums: adding a state is then a plain migration. Reason codes, which grow more often and are on two tables, are rows of `reason_codes`, which both reference: a new code is an `INSERT`.
- **Deleting a run deletes everything under it** (`ON DELETE CASCADE`: jobs, attempts, steps, logs, files, outputs, tokens, secret and identity releases, statuses, its webhook delivery and schedule fire), so retention (section 5) deletes runs. Deleting a runner keeps its attempts, with `runner_id` set to null; a runner holding a lease can't be deleted. Every foreign key has an index that starts with its columns, so these deletes don't scan; a test checks it.
- **Rows written often stay narrow.** A lease renewal writes `job_leases`, not `jobs`; `runners.last_seen_at` is written at most every 30 s. Neither column is indexed, so those writes are HOT updates that touch no index. `jobs` and `job_attempts` leave room on each page (`fillfactor = 85`) and are vacuumed early.
- **Concurrency:** changes to a run's jobs are serialized by locking the run's row (section 4), and jobs have a `lease_seq` that fences stale runners. Runs and jobs also have a `version`, a change counter that every update adds one to; a job's also grows when its steps or services change. A trigger announces every changed version on `hod_runs` (`<org id> <run id>`, once per run per transaction), and the event stream sends only rows whose version grew; clients drop hints older than the version they hold ([rest-api.md](rest-api.md), section 6).
- **Credentials Hod checks are stored as SHA-256 hashes** (registration, access, job and push tokens), never in plain text.
- **Values Hod must give back are sealed:** pipeline secrets (`secrets`) and OIDC signing keys (`oidc_keys`) are encrypted with a data key of their own, which the secrets key wraps ([ADR-0018](adr/0018-secrets-storage.md), [secrets.md](secrets.md) section 4).
- **Logs are kept in blob storage** ([ADR-0009](adr/0009-blob-storage.md)). The one exception is a running attempt's log: its chunks wait in `log_chunks` (its services' in `service_log_chunks`), so they survive a server restart, until the attempt ends and they are joined into one blob per log and deleted. Rows there are only inserted and deleted, never updated. Each log's rows (`log_segments`, built as the bytes are stored) stay in Postgres while the attempt runs too, then move into one rows blob per log.

## 2. Tables

| Table | Key | Holds |
|---|---|---|
| `orgs` | `id` | `name` (unique) |
| `projects` | `(org_id, id)` | `name` (unique per org, never changed), `repo_url` (where the server clones from: for a forge's repository, its clone URL as last seen), `repo_key` (the URL's `hod_api::repo_key`, unique per org; null for a forge project whose name another repository took), `forge`, `forge_repo_id` (the forge's ID for the repository; with `forge`, unique per org) and `forge_repo` (its `owner/name` as last seen), all three null for a repository on no forge ([ADR-0023](adr/0023-repository-identity.md)), `default_branch`, `next_run_number` |
| `runs` | `(org_id, id)` | `project_id`, `number` (unique per project), `status`, `result`, `attempt`, `trigger` (the event type: `manual`, `push`, `tag`, `pull_request`, `schedule`), `sha`, `ref`, `event` (protobuf), `pipeline_ir` (protobuf), `concurrency_group` and `concurrency_policy` (its group, evaluated when it was planned; null without), `group_joined_at` and `group_admitted_at`, `cancel_code` and `cancel_reason` (how its jobs end once cancelled: `cancelled` or `superseded`), `created_at`, `started_at`, `finished_at`, `cancelled_at`, `version` |
| `jobs` | `(org_id, id)` | `run_id`, `name` (unique per run), `needs[]` (job names, each matrix as its instances), `runs_on[]`, `capabilities[]`, `matrix_of` (a matrix instance's job key, else empty), `matrix_index` (its place in the matrix, from 1), `fail_fast` and `max_parallel` (its matrix's, copied from the pipeline when the run is planned), `concurrency_group`, `concurrency_policy`, `group_joined_at` and `group_admitted_at` (its own group), `cancel_code` and `cancel_reason` (why a `canceling` job is being cancelled), `timeout_ms` (its `timeout:`, 0 for the server's default), `allowed_failure` (a failure its `allow_failure:` allows), `alone` (a host job with secrets: it runs alone on its runner, [secrets.md](secrets.md) phase S5), `status`, `result`, `reason_code`, `reason`, `attempt`, `run_attempt`, `max_attempts`, `retry_running`, `lease_seq` (the current lease), `queued_at`, `started_at`, `finished_at`, `version` |
| `job_attempts` | `(org_id, job_id, attempt)` | `run_attempt`, `runner_id`, `lease_seq`, `assigned_at`, `started_at`, `finished_at`, `result`, `reason_code`, `reason`, `exit_code` (of the step that failed it), `retry_rule` (the `retry:` rule that ran the job again after it, if any): one row per assignment, written when the job is assigned and never changed once the attempt has ended, except for its log's state: `events_seq` (the last runner event stored), `log_received` (bytes of the log stream received), `log_len` (log bytes kept) and `log_stored` (the log is in blob storage) |
| `job_leases` | `(org_id, job_id)` | `runner_id`, `lease_seq`, `expires_at`: the lease of an assigned, running or canceling job, from its assignment until the lease ends |
| `log_chunks` | `(org_id, job_id, attempt, offset)` | `data`: a running attempt's log, chunk by chunk, until it is in blob storage |
| `job_services` | `(org_id, job_id, attempt, name)` | `idx` (the order they appeared), `image`, `status` (`starting`, `ready`, `exited`), `exit_code`, `ready_at`, `exited_at`, `log_received` and `log_len` (the service's log, as for the attempt's): an attempt's services ([pipeline-format.md](pipeline-format.md), section 14) |
| `service_log_chunks` | `(org_id, job_id, attempt, service, offset)` | `data`: a running attempt's service's log, like `log_chunks` |
| `log_models` | `(org_id, job_id, attempt, log)` | `version`, `fed`, `rows`, `ignored`, `finished`, `state`: each log's terminal model ([logs.md](logs.md)); `log` is `''` for the job's, else the service's name |
| `log_segments` | `(org_id, job_id, attempt, log, first_n)` | `count`, `first_ts`, `last_ts`, `errors`, `warnings`, and `data` (compressed rows) or `blob_offset`/`blob_len` once archived |
| `log_styles` | `(org_id, job_id, attempt, log, idx)` | `style`: a log's style table |
| `log_groups` | `(org_id, job_id, attempt, log, id)` | `parent`, `kind` (`setup`, `step`, `group`), `step`, `title`, `first_n`, `last_n`, `collapsed`: the group tree |
| `log_marks` | `(org_id, job_id, attempt, log, n)` | `level`: rows the program marked with a workflow command |
| `steps` | `(org_id, job_id, attempt, idx)` | `name`, `outcome` (`success`, `failure`, `skipped`, `cached`, `cancelled`, `timed_out`), `allowed`, `exit_code`, `reason`, `started_at`, `duration_ms`, `log_offset` (where the step starts in the job's log) |
| `job_files` | `(org_id, job_id, blob_key)` | `size`, `sha256`: a succeeded job's file archives |
| `job_file_reservations` | `(org_id, job_id, attempt, sha256)` | `size`: archives an attempt's `PrepareUpload` signed URLs for, which `HOD_JOB_FILES_LIMIT` counts |
| `job_output_values` | `(org_id, job_id, name)` | `value` (`jsonb`: `"1.2.0"`, `true`, `42`, `["a"]`): a succeeded job's outputs ([pipeline-format.md](pipeline-format.md), section 15), written in `CompleteJob`'s transaction and read when the scheduler decides the jobs that need it. Not a column of `jobs`, which is updated often, and not in blob storage, since deciding `if:` reads them |
| `runners` | `(org_id, id)` | `pool`, `name`, `labels[]`, `capabilities[]`, `os`, `arch`, `version`, `slots`, `ephemeral`, `status`, `public_key` (Ed25519, [ADR-0013](adr/0013-runner-identity-and-job-tokens.md)), `last_seen_at` |
| `registration_tokens` | `(org_id, id)` | `pool`, `token_hash` (unique), `one_time`, `source` (`config` for the bootstrap token, `api`), `expires_at`, `used_at` |
| `runner_access_tokens` | `(org_id, token_hash)` | `runner_id`, `expires_at`: a runner's 1 h access tokens ([ADR-0013](adr/0013-runner-identity-and-job-tokens.md)) |
| `runner_assertions` | `(org_id, runner_id, jti)` | `expires_at`: the signed assertions a runner has used, so none is used twice |
| `job_tokens` | `(org_id, token_hash)` | `job_id`, `lease_seq`, `kind` (`job` or `push`), `step_idx` and `push_refs` (a push token's step and ref patterns, [ADR-0014](adr/0014-git-through-the-server.md)), `created_at` |
| `hod_pushes` | `(org_id, project_id, git_ref, sha)` | `job_id`, `created_at`: refs Hod pushed, kept a day, so their push events start no run |
| `schedules` | `(org_id, id)` | `project_id`, `name` (unique per project), `cron`, `timezone`, `branch`, `overlap`, `catch_up_secs`, `only_if_changed`, `paused_at`, `next_fire_at`, `created_by` ([scheduling.md](scheduling.md)) |
| `schedule_fires` | `(org_id, id)` | `schedule_id`, `scheduled_for` (unique per schedule), `manual`, `status` (`pending`, `done`, `skipped`, `failed`), `reason`, `run_id`, `attempts`, `next_attempt_at`: one row per slot, so a slot fires once however many servers tick |
| `secrets` | `(org_id, id)` | `project_id` (null for org-wide), `name` (unique per project, or per org), `rule` (CEL), `version`, `kek_id`, `wrapped_key`, `ciphertext`, `created_by`, `updated_by`: the current value only, sealed ([secrets.md](secrets.md) section 4) |
| `secret_releases` | `(org_id, id)` | `job_id`, `attempt`, `step`, `project_id`, `secret_name`, `version`, `released_at`: which secret went to which step, recorded at assignment |
| `identity_releases` | `(org_id, id)` | `job_id`, `attempt`, `step`, `name`, `audience`, `jti`, `kid`, `issued_at`, `expires_at`: every OIDC token signed ([ADR-0019](adr/0019-oidc-issuer.md)) |
| `cache_entries` | `(org_id, project_id, scope, key)` | `kind` (`step` or `dependency`), `family` (a dependency cache's fallback, empty for steps), `blob_key` (unique), `size`, `sha256`, `job_id` (who wrote it), `created_at`, `last_used_at`: the step and dependency caches, by ref scope ([runner-protocol.md](runner-protocol.md) section 8). The first entry for a key wins (`ON CONFLICT DO NOTHING`) |
| `webhook_deliveries` | `(org_id, id)` | `forge`, `delivery_id` (unique per forge), `event`, `ref`, `sha`, `body`, `status`, `reason`, `run_id`, `attempts`, `next_attempt_at`, `received_at`, `finished_at` ([forges.md](forges.md)) |
| `commit_statuses` | `(org_id, id)` | `run_id` or `delivery_id`, `context` (unique per run, or per delivery), `job` and `attempt` (empty for the run's own), `forge`, `forge_repo`, `sha`, `state`, `description`, `target_url`, `started_at` and `completed_at`, `external_id` and `external_attempt` (a check run's ID, and the attempt it was posted for), `version`, `sent_version`, `attempts`, `next_attempt_at`, `claimed_until` (a sender's claim while it posts), `last_error`: the status Hod wants the forge to show, and how far sending it got |
| `reason_codes` | `code` | `result`: the result each reason code gives (`hod_api::ReasonCode::result`; a test compares them). Not org data. |
| `server_keys` | `name` | `secret`: server-wide keys, such as the one that signs blob URLs. Not org data. |
| `oidc_keys` | `kid` | `public_der`, the private key sealed like a secret (`kek_id`, `wrapped_key`, `ciphertext`), `activates_at`, `retires_at`: the RS256 keys every org's issuer signs with. Not org data. |

Indexes beyond the keys:
- `jobs (org_id, queued_at) WHERE status = 'queued'`: dispatch reads the oldest queued jobs. A partial index stays small, because queued jobs are few compared with finished ones.
- `job_leases (org_id, runner_id)`: a runner's jobs, for its `Sync`. The lease watcher reads all of `job_leases`, which holds only the jobs with runners, so `expires_at` has no index.
- `jobs (queued_at) WHERE status = 'queued'`: the queue timeout, across orgs.
- `runs (concurrency_group) WHERE status = 'waiting'` and `jobs (concurrency_group) WHERE` waiting to be admitted: admission finds groups with waiting members, across orgs. `runs` and `jobs (org_id, concurrency_group) WHERE` not ended: a group's members.
- Run pages and the CLI use the unique constraints: `jobs (org_id, run_id, name)` and `runs (org_id, project_id, number)`, read backwards for newest first.
- An index for each foreign key not covered by a key, such as `job_attempts (org_id, runner_id)` and `secret_releases (org_id, job_id)`; a test checks that none is missing.
- One for each background loop, partial where it can be: due schedules and fires, pending deliveries, unsent statuses, expired access tokens and assertions, old `hod_pushes`, and secrets and OIDC keys by the key that wraps them (for `rotate-key`).

## 3. State machines

A job's **status** says where it is; once it has ended, its **result** says how, and its **reason code** why ([GitHub's status/conclusion split, GitLab's `failure_reason`](research/prior-art.md)). `reason` keeps the explanation for people.

**Job status**, the unit of scheduling:

```
 pending ──(needs ended, if: true)──► queued ──(Sync claims it)──► assigned ──(runner renews it)──► running
    │                                  ▲  │                          │  │                            │  │
    │                                  │  │ no runner in time        │  └── lost, never started ─────┤  │
    │                                  │  │                          │      (free, up to 10)         │  │
    │                                  │  └── requeue ◄──────────────┴── lost after it started ◄─────┘  │
    │                                  │       (retry_running, fewer than max_attempts started)         │
    │                                  │                                                                │
    │                               cancel: pending, queued ──► ended (cancelled)                       │
    │                               cancel: assigned, running ──► canceling ──(runner stops it)──► ended
    └──(decided without running)──► ended                                 completes, or loses it        ▲
                                                                          (CompleteJob) ────────────────┘
```

- `pending`: waiting for the jobs it needs.
- `waiting`: held back by something other than needs: a matrix's `max_parallel`, or its concurrency group (it has joined the group and waits to be admitted); later approvals.
- `queued`: ready to run; dispatch can claim it.
- `assigned`: claimed by a runner with a lease, not yet confirmed.
- `running`: the runner has renewed its lease (`Sync` or `PushJobEvents`): it has the job. Its attempt's `started_at` is stamped.
- `canceling`: its run was cancelled while a runner had it; `Sync` and `PushJobEvents` tell the runner to stop it, and it ends when the runner completes it as `cancelled` or its lease expires.
- `ended`: see the result.

**Job result**, set when the job ends: `success`, `failure` (the pipeline's fault), `error` (Hod's or the infrastructure's fault), `cancelled`, `skipped`, and `timed_out` (the job or a step ran out of time). In CEL, `jobs.<name>.result` has four values: `error` and `timed_out` read as `failure`, so `if: jobs.deploy.result == "failure"` also catches infrastructure errors, and the pipeline format doesn't change. A failure its `allow_failure:` allows (`allowed_failure`) keeps its result but reads as `success` there, to `fail_fast` and to the run's result.

**Reason code**, set when a job ends without success. The code decides the result (`hod_api::ReasonCode::result`), so the classification lives in one place; runners report `success`, `failure` or `cancelled` with a code, and the server derives `error` from the code.

| Code | Result | Set by |
|---|---|---|
| `script` | failure | engine: a step failed |
| `oom` | failure | engine: a step failed after the kernel's OOM killer killed a process of the job, in any of its containers (execution.md, section 1) |
| `missing_output` | failure | engine: a declared file or output doesn't exist |
| `bad_output` | failure | engine: an output isn't of its declared type, or is over 16 KiB (64 KiB per job) |
| `secret` | failure | the server, at assignment: a granted secret isn't set, its rule doesn't release it to the run, or the run is a fork's; engine: a granted secret has no value (`hod local run`) |
| `output_conflict` | failure | engine: two needed jobs have one path with different contents; `decide_job`, engine: instances of a needed matrix wrote different values for an output the job reads |
| `expression` | failure | `decide_job` (`if:`), engine (`image`, `env`, a step's `if:` or `env`) |
| `config` | failure | engine: an image tag its registry doesn't have, an invalid image reference, `docker: true` or services on a host job (execution.md, section 1); never retried, never allowed |
| `setup` | error | engine: image pull (the registry didn't answer), container start, workspace |
| `storage` | error | engine: fetching a needed job's files or storing its own failed (on a runner, after the supervisor's retries) |
| `checkout` | error | runner: cloning the source failed |
| `runner_error` | error | runner: the job process died without a result; server: assigned 10 times without starting |
| `runner_lost` | error | lease watcher, lost reply: the runner stopped renewing a job it had started |
| `no_runner` | error | queue timeout: no runner took the job (24 h by default) |
| `condition` | skipped | `decide_job`: `if:` was false |
| `dependency` | skipped | `decide_job`: a needed job didn't succeed |
| `cancelled` | cancelled | cancel |
| `superseded` | cancelled | admission: a newer member of the job's (or its run's) concurrency group |
| `timeout` | timed_out | engine: the job or a step ran out of time; lease watcher: a runner let the job run past it |

**Attempts** ([Buildkite's jobs and retries](research/prior-art.md)):
- Every assignment is an attempt with its own `job_attempts` row, which is never changed once the attempt has ended. `jobs.attempt` counts assignments over the job's whole life, across reruns, so logs and steps (keyed by it) stay unique.
- A job whose runner disappears is retried automatically, as below. Otherwise a job is retried only by its pipeline's `retry:` rules: when a runner completes it with `failure`, `timed_out` or `error`, `CompleteJob` checks the rules against the cause (the failing step's exit code from `steps`) and the attempts each rule added in this run attempt (`job_attempts.retry_rule`). A match closes the attempt with the rule and queues the job again, in the same transaction; otherwise the job ends, with `allowed_failure` if its `allow_failure:` allows the failure. Jobs being cancelled are never retried, except one the lease watcher stopped for running out of time: its runner's `cancelled` ends the attempt `timed_out`, and the rules for timeouts apply. Every other way a job ends goes through the same decision: a lost runner once its free retries are used up (below), and the queue timeout (`no_runner`: allowed, never retried).
- An attempt that never started (the reply with the assignment was lost, or the runner died before renewing the lease) costs nothing: the job goes back to the queue. After 10 such attempts in one run attempt, the job ends as `error` / `runner_error`, so a broken runner can't loop forever.
- An attempt that started counts against `max_attempts` (3), unless a `retry:` rule ran the job again after it (the rule's own limit applied): the job is requeued until three such attempts have started in this run attempt, then ends as `error` / `runner_lost`, unless a `retry:` rule for errors runs it again or its `allow_failure:` allows it. A job with `retry_running = false` (every job in a concurrency group, and deploy jobs later) is never requeued once started: it might still be running.
- A `canceling` job whose runner disappears ends `cancelled`, never requeued.

**Run status**, derived from its jobs, never set directly:
- `waiting` while the run is in a concurrency group that hasn't admitted it (its jobs stay `pending`);
- `queued` while no job has started;
- `running` once any job is `assigned` or later;
- `canceling` once cancelled (`cancelled_at` is set), until every job has ended;
- `ended` when every job has.

**Run result**, once ended: `success` if every job succeeded, was skipped or failed allowed; `cancelled` if the run was cancelled, or if the other jobs were cancelled (a job its own concurrency group superseded or skipped, or `fail_fast` siblings left cancelled when only the failed instance was rerun and passed: nothing failed, as on GitHub); otherwise `failure` (a job ended with `failure`, `error` or `timed_out`).

**Run attempt**: `runs.attempt`, from 1. Rerunning an ended run's jobs starts its next attempt (GitHub's `run_attempt`): the jobs rerun get `run_attempt` set to it, and the engine passes it to steps as `HOD_RUN_ATTEMPT`. Jobs not rerun keep their results, files and `run_attempt`.

**Webhook delivery**: `pending` when stored, then `done` (it started a run; `run_id` set in the run's own transaction), `ignored` (an event that doesn't start runs, stored that way at once; or `on:` doesn't fire, or no pipeline file) or `failed` (the pipeline doesn't compile, or fetching failed after its retries). Ended deliveries are deleted after 30 days.

**Commit status**: every change Hod wants shown bumps `version`; the sender posts the newest version and records it in `sent_version`. `version > sent_version` means "to send". A status it gives up on (not retryable, or unsent for 24 h) is marked sent with its `last_error`.

**Runner**:
- `online` after `RegisterRunner`;
- `draining`: no new jobs. The status exists, but nothing sets it yet (runner-protocol.md, Not yet);
- `gone` when it deregisters, when its ephemeral job ends, or when the lease watcher finds it unseen for `runner_forget` (`HOD_RUNNER_FORGET`, 14 days; 10 minutes for an ephemeral runner). A runner unseen for 10 minutes (`runner_offline`) but not gone is offline: derived from `last_seen_at`, not stored, so it keeps `online` or `draining` and is back when it next calls. It gets no jobs, since it doesn't poll, and doesn't count as online for the `no_runner` hint. A gone runner's credential stops working: it registers again. Its jobs' leases stop renewing and their job tokens stop working at once; the jobs are taken from it when their leases expire. A draining or gone runner is leased no job, even by a long poll that started before.

## 4. Transactions

Every transition is one transaction, and two servers racing on the same row can't both win.

- **Plan a run**: take the run's number from its project (`UPDATE projects SET next_run_number = next_run_number + 1`, which also serializes concurrent triggers), insert the run and all its jobs as `pending` (a job whose concurrency group doesn't evaluate is inserted ended, `expression`), with their groups (the run's joins at once), then advance it. One transaction, so a run is never half-created. Projects are found by their forge repository's ID, or by URL key for a repository on no forge, and created on the first trigger ([ADR-0023](adr/0023-repository-identity.md)). A run from a webhook marks its delivery `done` in the same transaction, only if it is still `pending`; otherwise the transaction rolls back, so a delivery never starts two runs.
- **Advance a run** (`hod-server/src/advance.rs`):
  - lock the run's row (`SELECT … FOR UPDATE`), so changes to one run's jobs are decided one at a time;
  - decide each `pending` job whose needs are all terminal with `hod_pipeline::decide_job`, the rules `hod local run` uses: queue it, skip it, or fail it (an `if:` that doesn't evaluate). Repeat until nothing changes, so skips cascade;
  - `fail_fast`: when an instance of a matrix with `fail_fast` failed (`failure`, `error` or `timed_out`) in the run's current attempt, end its `pending`, `waiting` and `queued` siblings as `cancelled` and move `assigned` and `running` ones to `canceling`. Failures of earlier attempts don't count, so rerunning one instance doesn't cancel it again;
  - `max_parallel`: per matrix, `queued`, `assigned`, `running` and `canceling` instances take a slot each; `queued` instances keep theirs first, then `waiting` ones are queued in matrix order, and the rest become `waiting`. An instance with a group of its own that hasn't admitted it takes no slot: it joins the group, and competes for a slot once admitted, so one waiting for a busy group doesn't hold back a sibling whose group is free. Every change that frees a slot (a completion, a lost lease, a cancel, a rerun) runs `advance` under the run's lock, so the limit holds with several servers and dispatch doesn't change: `waiting` jobs are never dispatch candidates and never hit the queue timeout;
  - concurrency groups: a job with a group that would be queued but isn't admitted joins the group (`waiting`, `group_joined_at` set); an admitted one waiting only for its group is queued. A job whose group is its run's own rides on the run's admission. `advance` never takes a group's lock: admitting is admission's (below);
  - these passes are computed in memory, each seeing what the one before chose, and each job's final change is written once;
  - in a run waiting for its group instead: change nothing (its jobs stay `pending`);
  - in a cancelled run instead: end `pending` and `queued` jobs with the run's `cancel_code` and `cancel_reason`, and move `assigned` and `running` ones to `canceling` with them;
  - recompute the run's status and result;
  - when anything changed in a run with a group or jobs with one, or a job with a group ended in this transaction (its `finished_at` is the transaction's `hod_now()`; it frees the group even when nothing else changes), `pg_notify('hod_groups', <org ID>)`, so admission looks again;
  - for a run on a forge, upsert the run's own commit status (`hod (<trigger>)`) and each job's (`hod/<job> (<trigger>)`) when they changed, and `pg_notify('hod_statuses', …)` ([forges.md](forges.md)).

  There is no background loop: advancing runs in the same transaction as whatever changed a job (planning, cancelling, a job's completion), so no change is missed.
- **Cancel a run**: set `cancelled_at`, `cancel_code` and `cancel_reason` (once: the first cancel's reason stays), then advance. `canceling` jobs are left to their runners, which `Sync` and `PushJobEvents` tell to stop; when one completes `cancelled`, it ends with the cancel's code and reason, not the runner's. A job that loses its runner while `canceling` ends with them too.
- **Rerun a run** (`advance::rerun`): lock the run, which must have ended (otherwise 409); add one to `attempt`, clear `cancelled_at` and the cancel's reason, and join the run's group again (`group_joined_at = hod_now()`, not admitted); reset the chosen jobs to `pending` (clearing their result, reason, timestamps, group admission, `job_files` and `job_output_values`, with `run_attempt` set to the new attempt); advance. With `failed`, the chosen jobs are those whose result is `failure`, `error`, `cancelled` or `timed_out`, and every job that needs them, transitively; with `all`, every job; a job's name picks it, and a matrix's job key every instance. Jobs that succeeded keep their files and outputs, so the jobs that need them get them as before.
- **Admit group members** (`hod-server/src/concurrency.rs`), for each group with waiting members, in its own transaction:
  - take the group's advisory lock (`pg_advisory_xact_lock(<"kgrp">, hashtext(<org>/<group>))`, blocking, so it sees every member that left before it got the lock);
  - read the group's members that haven't ended, in the order they joined;
  - for each waiting member, in turn, apply its policy to the members ahead of it from other runs: `buffer_one` supersedes the waiting ones, `cancel_other` all of them, `skip` supersedes the member itself if any is ahead. A member being cancelled holds the group until it has ended;
  - if no member holds the group, admit the first that still waits (`group_admitted_at`);
  - lock the runs it changes, in ID order: a superseded run is cancelled with `cancel_code = 'superseded'`, a superseded job ends (or becomes `canceling`) with it; then advance each.

  A group's occupancy only grows here, under its lock, and may shrink anywhere, so the one-at-a-time rule holds with several servers. Every server runs admission when `hod_groups` is announced, and every 5 s. A group whose pass fails is logged and left for the next sweep; the groups after it are still admitted.
- **Lock order.** Every transaction that changes a job's status locks the job's run first, then the job, as `advance` does. Admission takes a group's lock before any run's, and nothing else takes group locks, so a transaction holding a run never waits for a group. Two transactions then never wait on each other in a cycle. Renewing a lease and recording steps touch only the job's own rows and take no run lock. A job's lease row goes with the job: whatever ends a lease locks the run, then the job, then deletes `job_leases`.
- **Dispatch** (`Sync`; `advance::dispatch`), which also inserts the attempt's `job_attempts` row:
  - read the oldest queued jobs whose `runs-on` labels and capabilities the runner covers (`runs_on <@ $labels AND capabilities <@ $caps`), without locking them;
  - for each candidate, in its own transaction: lock its run with `FOR UPDATE SKIP LOCKED`, moving on to the next candidate if another transaction holds it; then `UPDATE jobs SET status = 'assigned', lease_seq = lease_seq + 1, attempt = attempt + 1 WHERE … AND status = 'queued'`, which matches nothing if another server took the job first, and insert its `job_leases` row (runner, `lease_seq`, `expires_at = hod_now() + $ttl`); then advance the run (it is `running` from its first assignment). A job marked `alone` goes only to a runner that holds no job, and a runner that holds one gets nothing else; a busy runner whose oldest candidate is `alone` gets nothing newer, so it drains and the job isn't passed over.
- **Release secrets** when the assignment is sent: every step the job will run that is granted a secret needs it set, its rule true for the run's event, and the run not a fork's. Otherwise the job fails with `secret` before it starts. Each release is a `secret_releases` row ([secrets.md](secrets.md) section 5).

  Several servers can dispatch at once without blocking each other or handing out the same job. A single `UPDATE … WHERE id = (SELECT … FOR UPDATE SKIP LOCKED)` would be one statement, but it locks the job before its run, the opposite of `advance`, and can deadlock against a concurrent cancel.
- **Wake-ups:** a transaction that queues a job runs `pg_notify('hod_jobs', <org ID>)`, which Postgres delivers at commit and drops on rollback. Each server `LISTEN`s and wakes the long polls it holds for that org.
- **Renew a lease**: one statement checks that the runner holds the lease (`job_leases.runner_id` and `lease_seq`, and the job's `lease_seq`) and sets `job_leases.expires_at = hod_now() + $ttl`. The first renewal also moves `assigned` to `running` and stamps the attempt's `started_at`. `Sync` always extends the lease, because the runner times its leases by its Syncs (runner-protocol.md §5). `PushJobEvents`, which comes twice a second, extends it only when less than half is left, and otherwise only checks it.
- **Report and complete** (`PushJobEvents`, `CompleteJob`): every update carries the `lease_seq` from the assignment, and must match the job's and its `job_leases` row's, so a stale runner's write matches no row and is refused with `FAILED_PRECONDITION`. This is the fencing from runner-protocol.md §5.
- **Lease watcher:**
  - a background loop on one server at a time, guarded by a session advisory lock (`pg_try_advisory_lock`) on a connection of its own, outside the pool. No transaction stays open while the sweep works (it stores logs in blob storage), and the lock goes when a dying server's connection does. The cache collector and the log archiver are guarded the same way;
  - for each expired lease: lock the run, close the attempt, then requeue the job or end it (the attempt rules in section 3), but only if the lease is still the one that expired (`… AND lease_seq = $seq`), so a sweep racing a `CompleteJob` changes nothing. A lost reply (a `Sync` that doesn't list a job leased to the runner) is handled the same way, at once;
  - mark runners not seen for `runner_forget` (14 days; `runner_offline`, 10 min, for ephemeral ones) `gone`;
  - end jobs queued for longer than `queue_timeout` (24 h) as `error` / `no_runner`. Until then, the API's job `reason` says when no online runner offers what a queued job needs;
  - stop `running` jobs past their time limit (their `timeout_ms`, else the server's `job_timeout`, at most `max_job_timeout`) by more than the cancel grace and two lease renewals: lock the run and, if the attempt the scan found is still the job's and still `running`, move the job to `canceling` with `cancel_code = 'timeout'`, advance. It ends `timed_out` once its runner stops it or its lease expires. Runners enforce the limit themselves; this is the backstop.
- **Deliveries**: each org's are processed one at a time, oldest first, by the server that holds the org's advisory lock (`pg_try_advisory_lock(<"kwhk">, hashtext(<org>))`, on a connection of its own, as the lease watcher's): concurrency groups admit runs in the order they were created, so an org's deliveries must not race. A server works on up to 4 orgs at once, so one org's slow fetch doesn't hold up the others. A delivery stays due while it is processed; a server that dies drops the lock, and another takes it. One waiting to retry a failed fetch holds back the org's newer ones until it is retried (`next_delivery` takes only the org's oldest pending delivery, once it is due), so a retried push can't start its run after a newer push's. Woken by `pg_notify('hod_webhooks', …)` and a 5 s poll.
- **Statuses**: any server claims one row with `version > sent_version` that is due (`FOR UPDATE SKIP LOCKED`, `claimed_until` 2 min ahead), posts it, then sets `sent_version`, or backs off `next_attempt_at` (1 s doubling up to 5 min). The post must end within three quarters of the claim, or it counts as a failed post, and its result is saved only `WHERE claimed_until` is still the claim's: a server whose claim ran out changes nothing.
- **Schedules** ([scheduling.md](scheduling.md), section 4): a tick records each due slot as a `schedule_fires` row and moves the schedule's `next_fire_at` on, in one transaction, so a slot is recorded once however many servers tick. Fires are claimed one at a time across servers and start their run as a delivery does, marked `done` in the run's transaction.
- **Cache**: committing an entry evicts its scope's least recently used entries beyond the scope's cap (10 GiB), in the same transaction. Hourly, one server at a time (advisory lock `hodcach`) deletes entries unused for 7 days, evicts scopes still over the cap, and deletes cache blobs no entry refers to once they are older than a signed URL's lifetime plus an hour, so a blob still being uploaded is never deleted. A hit moves `last_used_at` forward at most once an hour.
- **Migrations:** sqlx's Postgres migrator takes an advisory lock, so servers starting together apply migrations once.

## 5. Not yet

- Retention: a garbage collector that deletes old runs in small batches (the cascades delete what is under them), their log and output blobs, and gone runners with no leases. The schema is ready for it (section 1); only cache entries and their blobs are collected so far.
- Fair dispatch between projects (today: oldest queued job first).
- Row-level security as a second guard for `org_id`.
- Partitioning, if batched deletes fall behind: range partitions on the UUIDv7 `id`, which every key already contains, so no key would change (unlike GitLab, which had to add a `partition_id` to its CI tables' keys).
- Fetching pipelines (through gitoxide, `hod-git`, with no git binary; `hod-server/src/git/fetch.rs`):
  - URLs with credentials in them are refused; private repositories are read with the forge's own credentials ([ADR-0014](adr/0014-git-through-the-server.md));
  - `https` URLs can still reach hosts on the server's own network. Webhooks only name repositories on a configured forge (their clone URL must start with its URL), and only the admin can trigger other URLs; admins restricting hosts comes later;
  - the server doesn't check that the commit is on the ref it is run for.
