---
title: Timeouts, retries and failures
description: "How long jobs may run, running them again, jobs that run out of memory, and failures that don't fail the run."
---

# Timeouts, retries and failures

```yaml
version: 0
on: [push]
jobs:
  test:
    timeout: 30m
    retry:
      - {when: [oom], max: 1}
      - {when: [timeout, error]}
    image: alpine:3.22
    steps:
      - run: ./integration-tests.sh
        timeout: 10m
  lint:
    allow_failure: true
    image: alpine:3.22
    steps:
      - run: ./lint.sh
      - run: ./check-links.sh
        allow_failure: {exit_codes: [2]}
```

## Timeouts

`timeout:` says how long a job, or a step, may run. When it runs out, the running step gets SIGTERM, then SIGKILL 10 seconds later, with every process it started. The step and its job end `timed_out`, which reads as `failure` in CEL. A job without `timeout:` gets 6 hours, or the server's `HOD_JOB_TIMEOUT`; `HOD_MAX_JOB_TIMEOUT` caps every job.

## Retries

`retry:` runs a job that didn't succeed again, as a new attempt, on any runner. It is a list of rules; the first one that matches and has attempts left runs the job again. `retry: 3` is short for `[{max: 3}]`.

| Key | Default | |
|---|---|---|
| `when` | all of them | `failure` (a step failed), `timeout`, `error` (setup, storage, checkout, a lost runner), `oom` (a step failed after a process ran out of memory; `failure` matches it too) |
| `exit_codes` | | Only failures of a step that exited with one of these. `when`, if given, must include `failure` or `oom` |
| `max` | `2` | More attempts this rule allows, at most 10 |

Cancelled and superseded jobs are never retried, and neither are jobs that fail with reason `config` (an image that doesn't exist, say) or `bad_output`.

## Out of memory

When the kernel kills a process of a job for lack of memory and a step fails, the job fails with reason `oom` rather than `script`. The process may be the step's own or one it started, such as a compiler under a build tool, and it may run in the job's container, a service, the job's Docker daemon (`docker: true`) or a component's container. The reason says how many processes were killed, where, and whether the machine ran out of memory or a container reached a memory limit:

```
step 3 (test) failed with exit code 101: the kernel killed 1 process in the job's container because the machine ran out of memory; run fewer jobs at once on this machine, or give it more memory or swap
```

The step's log has the same line, and the web UI marks the step "out of memory". `retry: [{when: [oom], max: 1}]` runs such a job again; the second attempt may land at a quieter time or on another runner. A job that runs out of memory every time needs a bigger runner, or fewer jobs beside it ([Runners: memory](../self-hosting/runners.md#memory)).

Hod reads the kernel's count from each container's cgroup, so this works for container jobs on Linux with cgroup v2, the default on current distributions and Docker. It doesn't work for jobs that run on the host or on cgroup v1: there, the step simply fails, often with exit code 137 (SIGKILL).

## Allowed failures

`allow_failure: true` allows every failure, timeout and error; `{exit_codes: [...]}` allows failures of a step that exited with one of those codes. A job allowed to fail keeps its real result, marked allowed, and reads as a success everywhere else: the jobs that need it run, `jobs.<name>.result` is `"success"`, and the run can succeed. It has no outputs.

On a step, the step's failure doesn't fail the job, and later steps run. Retries come first: only a failure no rule retries is allowed.
