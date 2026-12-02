---
title: A first pipeline
description: "Write a .hod/pipeline.yaml: jobs, steps, conditions, files, outputs, secrets and caches."
---

# A first pipeline

A pipeline lives in `.hod/pipeline.yaml` at the root of your project. The smallest one:

```yaml
version: 0
on: [push]
jobs:
  hello:
    image: alpine:3.22
    steps:
      - run: echo "hello from $HOD_JOB at $HOD_SHA"
```

Every job names the container image it runs in. There's no default "runner VM" with tools preinstalled: pick an image that has your toolchain (`node:22`, `golang:1.23`, `rust:1.90`, `python:3.13`). Steps run in order in one container, with `bash -eo pipefail` if the image has bash, else `sh -e`. The job starts in `/workspace`, which holds a copy of your project.

```sh
hod validate   # compile the pipeline and report every problem with file:line:col
hod plan       # what would run for a push to the current branch, and why
hod local run  # run it, in Docker
```

A pipeline for a Node project with tests, a build and a release step:

```yaml
version: 0

on:
  push:
    branches: [main]
    tags: ["v*"]
  pull_request: {}

vars:
  is_release: has(event.semver) && event.semver.prerelease == ""

jobs:
  test:
    if: changed("src/**", "test/**", "package.json", "package-lock.json")
    image: node:22
    cache: [npm]
    steps:
      - run: npm ci
      - run: npm test
        cache:
          inputs: [package-lock.json, src/, test/]

  build:
    needs: [test]
    image: node:22
    cache: [npm]
    env:
      NODE_ENV: production
    steps:
      - run: npm ci && npm run build
        files: [dist/]

  package:
    needs: [build]
    if: vars.is_release
    image: alpine:3.22
    steps:
      - name: tarball
        run: mkdir -p release && tar -czf "release/app-$VERSION.tar.gz" dist/
        env:
          VERSION: ${{ event.semver.version }}
        files: [release/]
```

What each part does:

- **`on`** says which events a forge would start runs for: pushes to `main` and tags starting with `v`, and pull requests. Schedules aren't here: they are created on the server (`hod schedule create nightly --cron 'H 3 * * *'`), and every pipeline runs on its project's schedules. `hod local run` runs your jobs whatever `on` says, so you can try any event; `hod plan` shows whether it would trigger.
- **`vars`** are named [CEL](https://cel.dev) expressions, computed once per run, that other expressions read as `vars.<name>`.
- **`if`** on a job or a step is a CEL expression. Every expression is type-checked when the pipeline is compiled, so a typo in a field name is an error from `hod validate`, not a job that silently never runs. Quote expressions that start with `!` or contain `: ` (YAML would read them otherwise).
- **`needs`** orders jobs. A job runs when every job it needs succeeded, and is skipped otherwise, unless its `if` reads their results (`if: jobs.test.result == "failure"` runs a job when `test` failed). Jobs without `needs` between them run at the same time.
- **`files`** on a step lists files or directories it produces. When the job succeeds, they are copied into every job that directly `needs` it, at the same paths. A job that fails keeps the ones that exist, so you can look at what it left behind. Besides `outputs` (below), nothing else passes between jobs: each job starts from a fresh copy of your project.
- **`outputs`** on a step declares typed values it writes, one file each in `$HOD_OUTPUTS`: `outputs: {version: string, publish: bool}` with `echo 1.2.0 > "$HOD_OUTPUTS/version"`. Jobs that directly `needs` it read them as `jobs.<job>.outputs.<name>`, type-checked, in `if:` and `${{ }}`. The types are `string` (trailing newlines dropped), `bool`, `int` and `list(string)` (a JSON array); each output is at most 16 KiB, so anything bigger goes in `files`.
- **`secrets`** on a step (or a job, for every step) grants it secrets by name: `secrets: [NPM_TOKEN, {name: SLACK, env: SLACK_TOKEN}]`. Each is a file in `$HOD_SECRETS`, and with `env` also a variable, for that step only; its value is `***` in the logs (also base64-, URL- or JSON-encoded), and the step is never cached. Values must be 8 bytes or more. `hod local run` asks where each comes from: `--secret NPM_TOKEN=env:NPM_TOKEN`, `=file:PATH` or `=cmd:"op read op://ci/npm/token"`, or prompts on a terminal.
- **`identity`** on a step (or a job) gives it a short-lived OIDC token signed by the Hod server, for clouds and Vault to trust instead of a stored key: `identity: {audience: sts.amazonaws.com}`, or a list of `{name, audience}` for several. Each token is a file in `/run/hod/identity/<name>` (`token` by default), refreshed while the step runs and masked in the logs; `$HOD_IDENTITY_TOKEN_FILE` is the first. Fork pull requests get none, and the step is never cached. `hod local run` signs no tokens: say where each one comes from with `--identity token=cmd:"vault print token"` or `=file:PATH`.
- **`env`** sets environment variables, on a job or a step. `${{ ... }}` is a CEL expression whose value is put into the variable. Values from the event reach scripts only through variables like this, never pasted into the script, so a branch name can't inject shell code.
- **`cache: [npm]`** on a job keeps npm's download cache between runs. Presets exist for `npm`, `pip`, `go` and `rust` (`hod plan --expand` shows what one becomes). Your own: `cache: [{paths: [$HOME/.m2/repository], key_files: [pom.xml]}]`; paths are expanded in the job's shell, so `$HOME` is the container's.
- **`cache.inputs`** on a step is the step cache: when nothing the step depends on changed (the files matching the inputs, its script, env, image, and the files it got from needed jobs), the step is skipped and its declared files are restored. Use it on steps whose result only depends on those inputs.

## Splitting a pipeline

When `.hod/pipeline.yaml` grows, move jobs into files under `.hod/jobs/` and keep only the wiring in the pipeline. A job with `from:` becomes a **group** of the jobs in those files:

```yaml
# .hod/pipeline.yaml
jobs:
  build:
    from: ./.hod/jobs/build.yaml
  package:
    from: ./.hod/jobs/package.yaml
    needs: [build]
    if: vars.is_release
```

```yaml
# .hod/jobs/build.yaml
jobs:
  web:
    image: node:24
    steps:
      - run: npm ci && npm run build
        files: [dist/]
  docs:
    needs: [web]
    steps:
      - run: ./build-docs.sh
```

A group file has one key, `jobs:`. Its jobs are named `<group>/<job>` in the run (`build/web`, `build/docs`), and inside the file they name each other by their short names: `needs: [web]`, `jobs.web.outputs.version`. The entry in the pipeline sets only `from`, `needs`, `if` and `matrix`, which apply to every job of the group, and `needs: [build]` waits for all of them. [Job groups](../reference/pipeline.md#job-groups) has the rules.

## Common conditions

| You want | Write |
|---|---|
| A push to the default branch | `event.type == "push" && event.is_default_branch` |
| A release tag (`v1.2.0`, not `v1.2.0-rc.1`) | `has(event.semver) && event.semver.prerelease == ""` |
| Any version tag, release candidates too | `has(event.semver)` |
| A release of one package in a monorepo (`api/v1.2.0`) | `has(event.semver) && event.semver.prefix == "api/"` |
| Files under some paths changed | `changed("api/**", "proto/**", "buf.yaml")` |
| A pull request into `main` | `has(event.pull_request) && event.pull_request.base_branch == "main"` |
| Only on the `nightly` schedule | `event.type == "schedule" && event.name == "nightly"` |
| Not on schedules | `event.type != "schedule"` |

`changed()` takes up to ten string patterns, with the same rules as `cache.inputs`: `*` stays within a directory, `**` crosses directories, a directory name (`docs`) covers everything under it, and `./src` is the same as `src`. When Hod doesn't know what changed (tags, manual and scheduled runs, `hod local run` without `--changed`), `changed()` is true, so the work runs.

## Values Hod gives you

In expressions (`if:`, `vars`, `${{ }}`) the event is `event`, and in every step's environment Hod sets the variables in the last column:

| Event field | Example | Environment variable |
|---|---|---|
| `event.type` | `"push"`, `"pull_request"`, `"tag"`, `"manual"`, `"schedule"` | `HOD_EVENT` |
| `event.ref` | `"refs/heads/main"` | `HOD_REF` |
| `event.sha` | `"3f9c2a1…"` | `HOD_SHA` |
| `event.short_sha` | `"3f9c2a1"` | |
| `event.branch` | `"main"` (pushes, scheduled runs, and manual runs on a branch) | `HOD_BRANCH` |
| `event.is_default_branch` | `true` for a push to the default branch | |
| `event.tag` | `"v1.2.0"` (tags only) | `HOD_TAG` |
| `event.name` | `"nightly"`: the schedule's name (scheduled runs only) | `HOD_SCHEDULE` |
| `event.semver` | set for version tags: `prefix`, `major`, `minor`, `patch`, `prerelease`, `build`, `version` (`"1.2.0-rc.1"`, without `v` or prefix) | |
| `event.before_sha` | the commit before a push | |
| `event.changed_files` | `["src/app.ts"]` | |
| `event.commit_messages` | the pushed commits' messages | |
| `event.repository` | `full_name`, `default_branch`, `forge` | |
| `event.actor` | `login` | |
| `event.pull_request` | set for pull requests: `number`, `title`, `base_branch`, `head_branch`, `from_fork`, `draft`, `labels` | `HOD_BASE_BRANCH` (`base_branch`) |

Steps also get `CI=true`, `HOD=true`, `HOD_JOB`, `HOD_RUN_ID`, `HOD_RUN_ATTEMPT`, `HOD_WORKSPACE`, `HOD_OUTPUTS` (the directory a step writes its `outputs` to) `HOD_SECRETS` (the directory holding the step's granted secrets, one file each) and, for a step granted `identity`, `HOD_IDENTITY_TOKEN_FILE`. Hod's own variables (`HOD` and the `HOD_*` names in this section) can't be set in `env:`; other names, such as `HOD_SERVER` for a job that calls `hod`, can.
