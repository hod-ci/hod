# Scheduling and Operational Pipelines

How Kiln runs pipelines that start from a schedule, a button or an API call instead of a push: nightly tests, performance sweeps, VM reboots, cleanup jobs and other operational work. Jenkins is strong here today, and Jenkins users will expect it.

An ops pipeline is an ordinary pipeline. It lives in a git repo (often a dedicated ops repo), compiles to the same IR, and uses the same runners, components and CEL. What's new is how it starts, how runs are kept from colliding, and what happens to its results.

---

## Summary

1. **Schedules live on the server, not in the pipeline** ([ADR-0017](../adr/0017-schedules-live-on-the-server.md)). They are created, changed, paused and run through the API and `kiln schedules`. **Every pipeline runs on its project's schedules**; jobs pick theirs with `event.name`.
2. **Five-field cron in an IANA time zone**, with Jenkins' `H` to spread schedules out. Intervals, calendars, one-time runs and exclusions come later.
3. **A scheduled run builds its branch's latest commit** (the default branch unless the schedule names one) and acts as `schedule`.
4. **Each slot fires once**, across servers. After downtime only the latest missed slot fires, within a catch-up window. `overlap` is the runs' concurrency group.
5. **Kiln never drops a slot silently:** every slot that doesn't start a run is recorded with the reason.
6. **Later:** typed inputs shared by `schedule`, `manual` and `api`, locks and resource pools, metrics reports, notifications, and an alert when a schedule stops succeeding.

---

## 1. Schedules on the server

```
kiln schedules create nightly --cron 'H 3 * * *' --timezone Europe/Berlin
kiln schedules create release-check --cron @daily --branch release/1.x --only-if-changed
kiln schedules list
kiln schedules pause nightly
kiln schedules run nightly          # now, paused or not
kiln schedules history nightly      # fires, skipped and failed ones too
```

```yaml
jobs:
  test:                              # runs on pushes and on every schedule
    steps: [{run: make test}]
  ecosystem:
    if: event.type == "schedule" && event.name == "nightly"
    steps: [{run: ./ecosystem.sh}]
```

- A schedule belongs to a project and has a name unique in it. Its runs have `event.type == "schedule"`, `event.name` (and `KILN_SCHEDULE`) set to that name, and the branch's fields as a push of it would.
- **No opt-in in the pipeline.** A pipeline runs on its project's schedules as it runs on a manual trigger; `on:` filters only push and pull request events. `on: schedule` is an error that points to `kiln schedules`. Jobs that shouldn't run on a schedule say `if: event.type != "schedule"`.
- **Creating or changing a schedule checks it:** the cron and time zone parse, the branch exists, and the pipeline at the branch's head compiles. A pipeline that doesn't compile, or a repository that can't be read now, is a warning, not a refusal: it may be fixed before the first slot.
- The project must exist: it is created by its first run (`kiln runs trigger`, or a webhook).
- **Why not in git:** the server would have to learn schedules from pushes, and every tool that does fails somewhere (Jenkins registers a cron only once the job runs; GitHub's schedules go missing silently). The org config repo can later declare schedules that the server applies, so changes can still be reviewed. See ADR-0017.

**Prior art:** GitLab's pipeline schedules (UI, run as their owner, `$CI_PIPELINE_SOURCE == "schedule"`), Buildkite's scheduled builds (cronline, branch, env), Woodpecker's crons (server-side, the pipeline filters `event: cron`), CircleCI's schedule triggers (moved out of `config.yml`), GitHub Actions (`on: schedule`, default branch only, UTC only).

## 2. When a schedule fires

- **Cron:** five fields (`minute hour day-of-month month day-of-week`), the usual ranges, lists and steps, `L`, `W` and `#`, names (`MON`, `JAN`), and the macros `@hourly`, `@daily` (`@midnight`), `@weekly`, `@monthly`, `@yearly` (`@annually`). No seconds, no years.
- **Time zone:** an IANA name, `UTC` by default. The server carries its own copy of the time zone database, so slim images work.
- **`H`** in a field is one value of that field, hashed from the project and the schedule's name, as in Jenkins: `H 3 * * *` fires every day at the same minute past 3, and another schedule's minute is likely another. `H(0-29)` picks within a range; `H/15` picks the offset of a step. `H` in the day of the month picks from 1 to 28, so it fires every month. Spreading schedules this way keeps fire times predictable (`kiln schedules list` shows them), which a random delay wouldn't.
- **Daylight saving:** when a time doesn't exist (clocks skip forward), it fires at the first valid time after it. When a time happens twice (clocks go back), it fires once, at the first.
- The shortest interval is a minute, cron's.

**Prior art:** [Jenkins' `H`](https://www.jenkins.io/doc/book/pipeline/syntax/#cron-syntax), [croner](https://github.com/hexagon/croner-rust) (the parser Kiln uses, which follows the Open Cron Pattern Specification), [Kubernetes CronJob](https://kubernetes.io/docs/concepts/workloads/controllers/cron-jobs/) (`timeZone`, `startingDeadlineSeconds`), [Temporal Schedules](https://docs.temporal.io/schedule) (intervals, calendars, exclusions, overlap, catch-up), [systemd timers](https://wiki.archlinux.org/title/Systemd_timer) (`Persistent=`).

## 3. Which commit, which identity

- **Branch:** the schedule's `branch`, or the repository's default branch when it names none (looked up when the slot fires, so a renamed default branch is followed).
- **Commit:** the branch's latest commit when the slot fires. The run is like a push of the branch: it uses and fills the branch's step cache, and posts commit statuses as `kiln/<job> (schedule)`, separate from the push contexts.
- **`only_if_changed`:** a slot is skipped (recorded, with the commit) when the branch is still at the commit of the schedule's last run. Off by default: ecosystem runs and scans should run whatever changed. Azure Pipelines does this by default; GitLab, Buildkite and Woodpecker don't have it.
- **Actor:** `schedule`. Runs don't act as whoever created the schedule, so nothing stops when that person leaves (GitLab's "take ownership" problem). A service account per schedule comes with RBAC (KIL-46): the identity for permissions, secrets and OIDC claims.
- **No pipelines without a repo.** Jenkins lets you define jobs in the UI; Kiln doesn't. Ops work goes in an ops repo, consistent with "the CI's own config lives in Git" in [VISION.md](../../VISION.md). Only *when* it runs is on the server.

## 4. Firing once, catch-up, overlap

**Firing once, across servers.** Every server ticks: it claims schedules whose next slot is due (`FOR UPDATE SKIP LOCKED`), records the slot as a fire and moves the schedule to its next slot, in one transaction. A fire is then taken by one server at a time and starts its run like a webhook delivery: it is marked done in the run's own transaction, so a slot never starts two runs. A fetch that fails is retried (10 s, doubling, at most 10 minutes) until the catch-up window closes; a branch that doesn't exist, or a pipeline that doesn't compile, fails the fire at once. A schedule that no longer parses (its time zone left the server's database) records the slot as skipped and is looked at again an hour later; once it parses, it fires at its next real slot, not at that hour.

**Catch-up.** When no server ran at a slot's time, only the **latest** missed slot fires, and only if it is at most `catch_up` old (an hour by default; a minute to a week). The other slots are recorded together as one skipped fire ("3 slots (… to …) missed while no server was running"). Pausing records nothing; resuming starts from the next slot after now. This is Kubernetes' and systemd's behaviour; Temporal can replay every missed slot, and GitHub drops them.

**`overlap`** decides what a run does while the schedule's previous run is still going. The schedule's runs share the concurrency group `schedule:<project>:<name>` ([pipeline-format.md](pipeline-format.md), section 12) with the policy:

| `overlap` | Behaviour |
|---|---|
| `skip` (default) | Don't run: the slot is skipped, with the run that holds the group (`app#12 is still running`). No run is created, so its commit statuses can't hide the running one's |
| `buffer_one` | Run after the current one; a newer one replaces it while it waits |
| `buffer_all` | Run each one after the one before |
| `cancel_other` | Cancel the current one (its `post:` steps will run, once they exist), then run |
| `allow` | No group: run side by side |

A pipeline's own top-level `concurrency:` wins over `overlap`, as it does over the built-in group of pull requests. Jobs can still declare groups of their own:

```yaml
jobs:
  reboot:
    concurrency: { group: '${{ "reboot-" + vars.host }}', policy: buffer_all }
```

**Later: resource pools.** Declared in the org config repo, like runner pools, they replace Jenkins' Lockable Resources plugin: a job waits (`waiting`) until it can take what it asks for (`resources: [{ pool: perf-lab, count: 1 }]`).

## Later: inputs

Typed inputs, declared once and shared by `schedule`, `manual` and `api` runs:

```yaml
inputs:
  host:    { type: string, pattern: "^vm-[a-z0-9-]+$" }
  dry_run: { type: bool, default: true }
```

- Inputs become the CEL variable `inputs`, **type-checked when the pipeline compiles**. A schedule would set values for them (`kiln schedules create … --input dry_run=false`), checked against the pipeline when it is saved.
- The UI shows them as a form for manual runs, with "re-run with the same inputs" on every run.
- Until then, a schedule's runs tell themselves apart by `event.name`.

## 5. Running near the infrastructure

- Runner pools inside private networks (`runs-on: [datacenter-eu]`). Runners connect outbound, so they work behind firewalls.
- **Dedicated pools** for performance work: one job per machine, no noisy neighbours.
- `checkout: false` for pure ops jobs (not in v0 yet).
- Credentials for SSH, Ansible and Vault come from short-lived tokens (for example SSH certificates issued through OIDC), not stored keys.
- **Long jobs:** timeouts of hours or days, kept alive by runner leases and heartbeats.
- **Cleanup on cancel** (with `post:` steps, not built yet): `post:` steps run when a job is cancelled, not only on success or failure.
- **Sweeps:** matrices with `max_parallel` and `fail_fast` are built ([pipeline-format.md](pipeline-format.md), section 11); matrices built from a previous job's output are still to come.

## 6. Results and alerts (later)

- **Metrics reports:** `reports:` gains a metrics type (benchmark results as time series). Kiln compares each run with a baseline, flags regressions, and shows trends per schedule.
- **Notifications on state changes** (pass to fail, fail to pass), not on every failure.
- **"Hasn't succeeded" alert:** `expect_success_within: 26h` on a schedule raises an alert if no run has succeeded in that time. This catches schedules that silently stopped.
- **Skipped runs are counted** (outside `catch_up`, blocked by `overlap`, paused) and shown on the schedules page, with a metric for alerting.
- **Owner** per pipeline, shown on the schedules page and used for alerts.

## 7. Operating schedules

- **Built:** `kiln schedules` creates, changes, pauses, resumes, runs now and deletes schedules, and shows each one's next fire times and fires (section 1). `kiln plan --event schedule --schedule nightly` and `kiln local run --event schedule --schedule nightly` plan and run a scheduled run locally.
- **Later:** the audit log of who changed what; a schedules page in the web UI with next fire times, last result, pause state, skipped slots and owner.
- **Safety for dangerous operations:** approval gates before manual runs (reusing `environment:` approvals), per-pipeline trigger permissions, and `dry_run` as a convention.

---

## Open questions

1. **Pause and git.** Does a pause expire? Who may pause, once there are roles?
2. **Resource pool rules.** Fairness and priority (can a manual run jump ahead of a scheduled one?), how long a job may wait for a resource, and a fixed lock order so jobs taking several resources can't deadlock.
3. **Cleanup time limit.** How long `post:` steps get after a cancel before they are forced to stop.
4. **Limits.** Maximum schedules per project; the shortest interval an admin may allow.
5. **Metrics.** Which benchmark formats `reports:` reads, how a baseline is chosen, and regression thresholds.
6. **Notifications: core or component?** State-change detection and the "hasn't succeeded" alert are platform features, but sending a Slack message is code (ADR-0005). Likely split: the core detects the event, a component delivers it.
7. **Schedules as code.** The org config repo declaring schedules that the server applies (ADR-0017), and how that meets schedules created by hand.
8. **Readable string syntax** (`Mon..Fri 09:00`) and `every:`, `calendar:`, `once:`, exclusions and active windows (Temporal's model).

Resolved (2026-11-25): schedules live on the server, not in git ([ADR-0017](../adr/0017-schedules-live-on-the-server.md)); any branch can have one; firing once across servers is the tick and fire design in section 4.
