# Scheduling and Operational Pipelines

How Kiln runs pipelines that start from a schedule, a button or an API call instead of a push: nightly tests, performance sweeps, VM reboots, cleanup jobs and other operational work. Jenkins is strong here today, and Jenkins users will expect it.

An ops pipeline is an ordinary pipeline. It lives in a git repo (often a dedicated ops repo), compiles to the same IR, and uses the same runners, components and CEL. What's new is how it starts, how runs are kept from colliding, and what happens to its results.

---

## Summary

1. **Three non-push triggers:** `schedule`, `manual` and `api`, sharing one typed input schema.
2. **Schedules follow Temporal's model:** several rules (`every`, `calendar`, `cron`, `once`), exclusions, time zone, jitter, overlap policy and a catch-up window.
3. **Schedules are defined in git and operated in the UI** (pause, resume, run now).
4. **Scheduled runs use the default branch's latest commit** and act as a per-pipeline service account.
5. **Locks and resource pools are core scheduler features**, and `overlap:` compiles to a concurrency group.
6. **Results and alerts:** metrics reports with baselines, notifications on state changes, and an alert when a schedule stops succeeding.
7. **Kiln never drops or silently disables a schedule.** Every skipped run is counted and visible.

---

## 1. Triggers and inputs

```yaml
on:
  manual:
    inputs: [host, reason, dry_run]        # which of the declared inputs the form shows
  api: {}                                   # POST to the Kiln API with inputs
  schedule:
    timezone: Europe/Berlin
    when:
      - cron: "0 3 * * *"
    inputs: { dry_run: false }

inputs:                                     # declared once, shared by all triggers
  host:    { type: string, pattern: "^vm-[a-z0-9-]+$" }
  reason:  { type: string, default: "scheduled" }
  dry_run: { type: bool, default: true }
```

- Inputs are declared **once** at the top level, with types and defaults. Each trigger supplies values.
- Inputs become the CEL variable `inputs` (`inputs.dry_run`), so they are **type-checked when the pipeline compiles**. A schedule that passes a string to a `bool` input fails before anything runs.
- The UI shows `manual` inputs as a form, with "re-run with the same inputs" on every run.
- The event schema (see [pipeline-format.md](pipeline-format.md), open question 1) gains `schedule`, `manual` and `api` event types.

## 2. Schedule format

Modelled on [Temporal Schedules](https://docs.temporal.io/schedule), written as YAML. All forms compile to one structured schedule in the protobuf IR, so `cron` is just another way to write it.

```yaml
on:
  schedule:
    timezone: Europe/Berlin            # IANA name; default UTC
    jitter: 10m                        # random delay so schedules don't all fire at :00
    overlap: skip                      # see section 4
    catch_up: 1h                       # after Kiln downtime, run missed slots only if within 1h
    active: { from: 2026-12-01, until: 2027-03-01 }   # optional
    when:
      - every: 6h                                                  # interval
      - calendar: { weekday: [mon, tue, wed, thu, fri], hour: 9, minute: 0 }
      - cron: "0 3 1,15 * *"                                       # familiar, compact
      - once: 2026-12-24T22:00                                     # one-time
    except:
      - calendar: { month: 12, day: [24, 25, 26] }
    inputs: { suite: full }
```

**Several schedules per pipeline**, each with its own inputs:

```yaml
on:
  schedule:
    - name: smoke
      when: [{ every: 1h }]
      inputs: { suite: smoke }
    - name: nightly
      timezone: Europe/Berlin
      when: [{ cron: "0 3 * * *" }]
      inputs: { suite: full }
```

**Rules:**
- `every`, `calendar` and `once` cover what cron handles badly. `cron` stays because everyone knows it.
- The minimum interval is set by the admin (default 1 minute).
- **Daylight saving:** when a scheduled time doesn't exist (clocks skip forward), the run fires at the next valid time. When a time happens twice (clocks go back), it fires once, at the first occurrence.
- No readable string syntax (`Mon..Fri 09:00`) in v0. Structured `calendar:` plus `cron:` and `every:` cover everything.

**Prior art:** [Temporal](https://docs.temporal.io/evaluate/features/schedules) (calendars, intervals, exclusions, jitter, overlap, catch-up), [AWS EventBridge Scheduler](https://docs.aws.amazon.com/scheduler/latest/UserGuide/schedule-types.html) (`rate`, `cron`, one-time `at`, IANA time zones, flexible windows), [systemd timers](https://wiki.archlinux.org/title/Systemd_timer) (readable calendars, `Persistent=` catch-up), [App Engine cron.yaml](https://docs.cloud.google.com/appengine/docs/standard/java/config/cron) (English intervals, per-job time zone).

## 3. Which config, which commit, which identity

- **Branch:** schedules are read from the **default branch only** in v0. Schedules in other branches, forks and PRs never fire.
- **Commit:** a scheduled run uses the **latest commit of the default branch at the moment it fires**.
- **Actor:** scheduled and API runs act as a **service account per pipeline**, created by Kiln. It is the identity for permissions, secrets, OIDC claims and the audit log. Manual runs act as the person who clicked, and need permission to trigger that pipeline.
- **No pipelines without a repo.** Jenkins lets you define jobs in the UI; Kiln doesn't. Ops work goes in an ops repo, consistent with "the CI's own config lives in Git" in [VISION.md](../../VISION.md).

## 4. Overlap, locks and resource pools

**`overlap:`** decides what happens when a run is due but the previous run of the same schedule is still going. Names follow Temporal:

| Policy | Behaviour |
|---|---|
| `skip` (default) | Don't start the new run; count it as skipped |
| `buffer_one` | Start one more run after the current one finishes; skip any beyond that |
| `buffer_all` | Queue every due run and start them one after another |
| `cancel_other` | Cancel the running one (its `post:` steps run), then start |
| `allow` | Run in parallel |

**`overlap:` compiles to a concurrency group** named after the pipeline and schedule, so there is one mechanism, not two. Pipelines can also declare groups and resources directly:

```yaml
jobs:
  reboot:
    concurrency: { group: '${{ "reboot-" + inputs.host }}', policy: buffer_all }
    resources: [{ pool: perf-lab, count: 1 }]
```

- **Concurrency groups** are built ([pipeline-format.md](pipeline-format.md), section 12): at most one run or job per group at a time, across the org's projects, with these policies (`buffer_all` by default), and `waiting` while a group is held.
- **Resource pools** are declared in the org config repo, like runner pools, and replace Jenkins' Lockable Resources plugin. A job waits (`waiting`) until it can take what it asks for.

## 5. Running near the infrastructure

- Runner pools inside private networks (`runs-on: [datacenter-eu]`). Runners connect outbound, so they work behind firewalls.
- **Dedicated pools** for performance work: one job per machine, no noisy neighbours.
- `checkout: false` for pure ops jobs.
- Credentials for SSH, Ansible and Vault come from short-lived tokens (for example SSH certificates issued through OIDC), not stored keys.
- **Long jobs:** timeouts of hours or days, kept alive by runner leases and heartbeats.
- **Cleanup on cancel:** `post:` steps run when a job is cancelled, not only on success or failure.
- **Sweeps:** matrices with `max_parallel` and `fail_fast` are built ([pipeline-format.md](pipeline-format.md), section 11); matrices built from a previous job's output are still to come.

## 6. Results and alerts

- **Metrics reports:** `reports:` gains a metrics type (benchmark results as time series). Kiln compares each run with a baseline, flags regressions, and shows trends per schedule.
- **Notifications on state changes** (pass to fail, fail to pass), not on every failure.
- **"Hasn't succeeded" alert:** `expect_success_within: 26h` on a schedule raises an alert if no run has succeeded in that time. This catches schedules that silently stopped.
- **Skipped runs are counted** (outside `catch_up`, blocked by `overlap`, paused) and shown on the schedules page, with a metric for alerting.
- **Owner** per pipeline, shown on the schedules page and used for alerts.

## 7. Operating schedules

- The schedule lives in git. **Pause, resume and "run now"** are UI and CLI actions, recorded in the audit log.
- **Schedules page:** next fire times, last result, pause state, skipped-run count, owner.
- `kiln plan --schedule` lists the next 10 fire times for a pipeline, like `systemd-analyze calendar`.
- `kiln run --event schedule --input suite=smoke` runs a scheduled pipeline locally.
- **Safety for dangerous operations:** approval gates before manual runs (reusing `environment:` approvals), per-pipeline trigger permissions, and `dry_run` as a convention.

---

## Open questions

1. **Pause and git.** Who can pause? Does a pause expire? On resume, do runs missed while paused catch up, or does `catch_up` apply only to Kiln downtime?
2. **Exactly-once firing with several servers.** Scheduling uses `SELECT … FOR UPDATE SKIP LOCKED` (see ARCHITECTURE.md); schedules need the same guarantee, plus defined behaviour when a server crashes mid-fire.
3. **Resource pool rules.** Fairness and priority (can a manual run jump ahead of a scheduled one?), how long a job may wait for a resource, and a fixed lock order so jobs taking several resources can't deadlock.
4. **Cleanup time limit.** How long `post:` steps get after a cancel before they are forced to stop.
5. **Limits.** Defaults for minimum interval, maximum job duration and maximum schedules per project.
6. **Metrics.** Which benchmark formats `reports:` reads, how a baseline is chosen, and regression thresholds.
7. **Notifications: core or component?** State-change detection and the "hasn't succeeded" alert are platform features, but sending a Slack message is code (ADR-0005). Likely split: the core detects the event, a component delivers it.
8. **Branches beyond the default.** Whether to allow schedules on chosen branches (for example nightly runs on `release/*`) after v0.
9. **Readable string syntax** (`Mon..Fri 09:00`). Skipped for v0.
