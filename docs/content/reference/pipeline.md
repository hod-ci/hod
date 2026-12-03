---
title: Pipeline reference
description: "Every key of .hod/pipeline.yaml: its type, its default and an example."
---

# Pipeline reference

A pipeline is the YAML file `.hod/pipeline.yaml` at the root of a repository. This page lists every key the format has. [A first pipeline](../start/first-pipeline.md) introduces them in order, with the event fields and variables Hod gives you.

The format is version 0. Every example on this page is a complete pipeline, compiled by Hod's tests. Editors can complete and check pipelines with the format's JSON Schema: see [Editor support](../start/editor.md).

## Rules for every key

- **Unknown keys are errors.** `hod validate` reports each with its `file:line:col`, and suggests the key you probably meant.
- **Keys planned but not built yet** (`environment`, `checkout`, `reports` and the others listed in [Not in v0 yet](#not-in-v0-yet)) fail with `not supported in v0 yet`.
- **Expressions are [CEL](https://cel.dev).** `if:` and `vars:` are expressions as written; every other string field takes a template, `${{ … }}`, whose value is put into the string. Expressions are type-checked when the pipeline compiles.
- **No `${{ }}` in `run:`.** Values reach scripts only through `env:`, as variables, so an event field such as a branch name can't inject shell code.
- **Quote** a value that starts with `{`, `[` or `!`, or that contains `: ` (a CEL ternary, say). Single quotes keep CEL's double-quoted strings as they are: `'${{ vars.ok ? "a" : "b" }}'`.
- **Durations** are written like `90s`, `30m`, `1h30m` or `2d`.

## Top level

| Key | Type | Default | |
|---|---|---|---|
| `version` | `0` | (required) | The format's version |
| `on` | list or map | (required) | Which forge events start runs ([`on`](#on)) |
| `vars` | map of expressions | | Named values computed once per run ([`vars`](#vars)) |
| `concurrency` | map | a group per pull request | How runs of this pipeline share a group ([Concurrency](#concurrency)) |
| `jobs` | map of jobs | (required) | The jobs, by name ([Jobs](#jobs)) |

## on

Which events a forge starts runs for: a list of event names, or a map from names to filters.

| Event | Filters | |
|---|---|---|
| `push` | `branches`, `tags` | Pushes of branches and tags. Without filters, every push. With filters, a branch push needs `branches` to match and a tag needs `tags` to |
| `pull_request` | `branches` | Pull requests, filtered by their base branch. Without filters, every pull request. Pull requests from forks don't run yet |

Filters are globs on the name, where `*` doesn't cross `/`. Manual runs (`hod run trigger`) and runs of the project's schedules start whatever `on:` says. `hod local run` runs any event you give it, and `hod plan` says whether the forge would have started it.

```yaml
version: 0
on:
  push:
    branches: [main, "release/*"]
    tags: ["v*"]
  pull_request:
    branches: [main]
jobs:
  test:
    image: alpine:3.22
    steps:
      - run: echo "$HOD_EVENT on $HOD_REF"
```

## vars

Named CEL expressions, evaluated once when the run is planned. Other expressions read them as `vars.<name>`. They can read `event` and the vars above them, not `jobs` or `matrix`.

```yaml
version: 0
on: [push]
vars:
  is_release: has(event.semver) && event.semver.prerelease == ""
  channel: 'vars.is_release ? "stable" : "nightly"'
jobs:
  publish:
    if: vars.is_release
    image: alpine:3.22
    env:
      CHANNEL: ${{ vars.channel }}
    steps:
      - run: echo "publishing to $CHANNEL"
```

### Expressions

- **`event`** is the event that started the run. Its fields, and which variable each one is also in, are listed in [Values Hod gives you](../start/first-pipeline.md#values-hod-gives-you).
- **`has(event.pull_request)`** tests whether a field is set. Reading a field that isn't set is an error when the expression runs.
- **`changed("src/**", "go.mod")`** is true when a changed file matches one of up to ten patterns (the rules of [`cache.inputs`](#steps)), and when Hod doesn't know what changed: tags, manual and scheduled runs, and `hod local run` without `--changed`. Its arguments must be string literals.
- **`event.semver`** is set for tags that are versions: an optional prefix ending in `/` or `@`, an optional `v`, then a semantic version. It has `prefix`, `major`, `minor`, `patch`, `prerelease`, `build` and `version`.
- The CEL `strings` and `bindings` extensions are on: `s.startsWith("x")`, `s.split("/")`, `list.join(",")`, `cel.bind(…)`.
- An expression too costly to run (over 1,000,000 cost units, by its estimate) is rejected when the pipeline compiles, and evaluation is bounded at run time.

## Jobs

`jobs:` maps names to jobs. A name starts with a letter or `_`, followed by letters, digits, `_` and `-`. Jobs run at the same time unless `needs:` orders them.

| Key | Type | Default | |
|---|---|---|---|
| `image` | template | the runner's default image | The container image the job runs in |
| `runs-on` | list of templates | any runner | Labels the runner must have |
| `needs` | list of job names | | Jobs that must end first |
| `if` | expression (bool) | `true` | Whether the job runs |
| `env` | map of templates | | Variables for every step |
| `steps` | list of steps | (required) | What the job runs ([Steps](#steps)) |
| `cache` | list | | Dependency caches ([`cache`](#cache)) |
| `fresh` | bool | `false` | Build from scratch, with no cache ([`fresh`](#fresh)) |
| `docker` | bool | `false` | A Docker daemon of the job's own |
| `services` | map | | Containers beside the job ([`services`](#services)) |
| `matrix` | map or list of maps | | Run the job once per combination ([`matrix`](#matrix)) |
| `fail_fast` | bool | `false` | With `matrix`: a failed instance cancels the others |
| `max_parallel` | int | | With `matrix`: at most this many instances at once |
| `concurrency` | map | | One member of the group at a time ([Concurrency](#concurrency)) |
| `timeout` | duration | `6h` (the server's `HOD_JOB_TIMEOUT`) | How long the job may run |
| `retry` | int or list of rules | | Run a failed job again ([`retry`](#retry)) |
| `allow_failure` | `true` or `{exit_codes}` | `false` | A failure doesn't fail the run ([`allow_failure`](#allow_failure)) |
| `secrets` | list of grants | | Secrets for every step ([`secrets`](#secrets)) |
| `identity` | map or list | | OIDC tokens for every step ([`identity`](#identity)) |
| `guards` | list of components | | Components that run for the whole job, such as an egress guard |
| `uses` | component reference | | Make the job from a template ([Components](#components)) |
| `from` | path or list of paths | | Make the job a group of jobs from files under `.hod/jobs/` ([Job groups](#job-groups)) |

### image and runs-on

`image:` names a container image, as `docker pull` would. Jobs without one run in their runner's default image (`debian:12-slim` unless the runner sets another), or on the runner's machine for `runs-on: [macos]` and `[windows]`. Steps run in order, in one container, with `bash -eo pipefail` if the image has bash, else `sh -e`. The job starts in `/workspace`, a copy of the repository at the run's commit, with `.git` read-only.

`runs-on:` lists labels a runner must all have. It can read `${{ matrix.* }}` and nothing else.

### needs and if

A job runs when every job in its `needs:` succeeded, and is skipped otherwise, unless its `if:` reads their results. In a job's `if:`, `jobs.<name>.result` is `"success"`, `"failure"`, `"cancelled"` or `"skipped"`, for the jobs in its `needs:` only.

```yaml
version: 0
on: [push]
jobs:
  test:
    image: alpine:3.22
    steps:
      - run: ./test.sh
  report:
    needs: [test]
    if: jobs.test.result == "failure"
    image: alpine:3.22
    steps:
      - run: echo "the tests failed"
```

A job that `needs:` another gets its [`files:`](#steps) and reads its [`outputs:`](#steps) as `jobs.<name>.outputs.<output>`. A job name with `-` reads as `jobs["build-linux"]`.

### cache

The dependency cache restores directories, such as a package manager's downloads, before the first step that runs, and saves them when the job succeeds. It only makes a job faster; it never skips work (the step cache, [`cache.inputs`](#steps), does that).

Each entry is a preset name or a map:

| Key | Type | |
|---|---|---|
| `paths` | list | Directories to keep. Expanded in the job's environment, so `$HOME` and the image's variables work, and `~/` is `$HOME/`. A relative path is inside the workspace |
| `key_files` | list of globs | Files whose contents make the key, such as lock files |

The presets are `npm`, `pip`, `go` and `rust` (cargo's registry and git checkouts). `hod plan --expand` shows what a preset becomes. Without an entry for the key, the newest entry of the same paths, job and image is restored, and a new one is saved when the job succeeds. Tag runs, and jobs that hold a secret, an identity or `push:`, don't use the dependency cache or the step cache: they build from scratch, so nothing another job wrote reaches what they release.

```yaml
version: 0
on: [push]
jobs:
  build:
    image: maven:3.9-eclipse-temurin-21
    cache:
      - paths: [$HOME/.m2/repository]
        key_files: [pom.xml]
    steps:
      - run: mvn -B package
```

### fresh

`fresh: true` makes a job build from scratch: it restores no dependency cache and no step cache, even a component's, and saves none. Use it on a job whose output is released but which holds no secret itself, such as a build whose files a publishing job `needs:`. A job that holds a secret, an identity or `push:` already builds from scratch; this keeps a cache that any job of the branch could have written out of what it publishes. A fresh job with `cache:`, or with a step that has `cache:`, doesn't compile.

```yaml
version: 0
on:
  push:
    branches: [main]
  pull_request: {}
jobs:
  test:                  # runs on every change: the cache speeds it up
    image: node:24
    cache: [npm]
    steps:
      - run: npm ci && npm test
  build-release:         # what ships: from scratch
    if: event.is_default_branch
    needs: [test]
    image: node:24
    fresh: true
    steps:
      - run: npm ci && npm run build
        files: [dist/]
  deploy:                # holds a secret: no cache either way
    needs: [build-release]
    image: node:24
    steps:
      - run: npx wrangler deploy
        secrets: [CLOUDFLARE_API_TOKEN]
```

### docker

`docker: true` gives the job a Docker daemon of its own, in a privileged container beside the job's, so steps can `docker build`, `docker run` and `docker compose up`. The job's image needs the `docker` CLI. On a server, only runners started with `--allow-docker` take these jobs.

### services

Containers that run beside the job for as long as it runs, such as a database for its tests. They are ready before the first step and removed with the job. The job and its services share one network namespace: steps reach a service at `localhost:<port>` and at `<name>:<port>`.

| Key | Type | |
|---|---|---|
| `image` | template | (required) The service's image. `name: image` is short for `{image: …}` |
| `env` | map of templates | Its variables |
| `command` | list | Arguments; replaces the image's `CMD` |
| `entrypoint` | list | Replaces the image's `ENTRYPOINT`, and drops its `CMD` |
| `ports` | list of ints | Ports to wait for |
| `ready` | string or `{run, timeout}` | A script, run in the service with `sh -c`, that exits 0 once the service is ready |

A service is ready when its `ready:` script succeeds; else when its image's `HEALTHCHECK` says healthy; else once its `ports:`, or the ports its image exposes, are listening. It has 60 seconds by default (`ready: {timeout: 2m}` changes that). A service that isn't ready in time fails the job with reason `setup`. Names are DNS labels (lowercase letters, digits and `-`), and two services of a job can't listen on the same port. Services only run beside container jobs.

```yaml
version: 0
on: [push]
jobs:
  test:
    image: golang:1.23
    matrix: {pg: ["16", "17"]}
    services:
      postgres:
        image: postgres:${{ matrix.pg }}
        env: {POSTGRES_PASSWORD: test}
        command: [-c, fsync=off]
      redis: redis:7
    steps:
      - run: go test ./...
        env:
          DATABASE_URL: postgres://postgres:test@localhost:5432/postgres
```

### matrix

A job with `matrix:` runs once per combination of values. The compiler expands it into one job per **instance**, named after its values: `test (linux, 1.22)`.

- `matrix:` is a map from keys to lists of values, or a list of such maps. Each map expands into every combination of its values, the first key outermost, and the instances are all of them, in order. A single value needs no list. There's no `include` or `exclude`: an instance that differs is another entry of the list.
- Values are strings as written: `1.20` stays `"1.20"`.
- `matrix.<key>` is a CEL `string` anywhere in the job: `image`, `runs-on`, `env`, `if`, services and steps. A key that only some entries set can't be read.
- `needs: [test]` waits for every instance and gets all their files. `jobs.test.result` reads the matrix as one: `failure` if any instance failed, else `cancelled` if any was cancelled, else `skipped` if all were skipped, else `success`.
- At most 256 instances per job, and 512 jobs per pipeline once expanded.

```yaml
version: 0
on: [push]
jobs:
  test:
    matrix:
      - os: [linux, macos]
        go: ["1.22", "1.23"]
      - os: windows
        go: "1.23"
    fail_fast: true
    max_parallel: 2
    runs-on: ["${{ matrix.os }}"]
    image: golang:${{ matrix.go }}
    steps:
      - run: go test ./...
```

### Concurrency

A concurrency group runs its members one at a time. `concurrency:` at the top makes each run of the pipeline a member; on a job, the job is one, across runs. Groups are shared by every project of the org, so two repositories can guard one deploy target.

| Key | Type | Default | |
|---|---|---|---|
| `group` | template | (required) | The group's name. Can read `event`, `vars` and a job's `matrix`, not `jobs` |
| `policy` | string | `buffer_all` | What a new member does when the group is busy |

| Policy | |
|---|---|
| `buffer_all` | Wait behind every member that joined earlier |
| `buffer_one` | Wait, and supersede the members waiting before it |
| `skip` | Don't run if the group is busy |
| `cancel_other` | Supersede every other member, running or waiting, then run |
| `allow` | No group: run in parallel. Top level only |

Without a top-level `concurrency:`, a pull request's runs share a group with `cancel_other`, so a new push supersedes the older runs; `concurrency: {policy: allow}` turns that off. Superseded members end `cancelled`. `hod local run` runs one run, so only jobs whose groups have the same name wait for each other.

```yaml
version: 0
on: [push]
concurrency:
  group: ci-${{ event.branch }}
  policy: cancel_other
jobs:
  deploy:
    concurrency: {group: deploy-production}
    image: alpine:3.22
    steps:
      - run: ./deploy.sh
```

### timeout

How long a job (or a step) may run. When it runs out, the running step gets SIGTERM, then SIGKILL 10 seconds later, with every process it started. The step and its job end `timed_out`, which reads as `failure` in CEL. A job without `timeout:` gets 6 hours, or the server's `HOD_JOB_TIMEOUT`; `HOD_MAX_JOB_TIMEOUT` caps every job.

### retry

Runs a job that didn't succeed again, as a new attempt, on any runner. `retry:` is a list of rules; the first one that matches and has attempts left runs the job again. `retry: 3` is short for `[{max: 3}]`.

| Key | Type | Default | |
|---|---|---|---|
| `when` | list | all three | `failure` (a step failed), `timeout`, `error` (setup, storage, checkout, a lost runner) |
| `exit_codes` | list of ints | | Only failures of a step that exited with one of these |
| `max` | int | `2` | More attempts this rule allows, at most 10 |

Cancelled and superseded jobs are never retried, and neither are jobs that fail with reason `config` (an image that doesn't exist, say) or `bad_output`.

```yaml
version: 0
on: [push]
jobs:
  test:
    timeout: 30m
    retry:
      - {exit_codes: [137], max: 2}
      - {when: [timeout, error]}
    image: alpine:3.22
    steps:
      - run: ./integration-tests.sh
        timeout: 10m
```

### allow_failure

`true` allows every failure, timeout and error; `{exit_codes: [...]}` allows failures of a step that exited with one of those codes. A job allowed to fail keeps its real result, marked allowed, and reads as a success everywhere else: the jobs that need it run, `jobs.<name>.result` is `"success"`, and the run can succeed. It has no outputs. On a step, the step's failure doesn't fail the job, and later steps run. Retries come first: only a failure no rule retries is allowed.

```yaml
version: 0
on: [push]
jobs:
  lint:
    allow_failure: true
    image: alpine:3.22
    steps:
      - run: ./lint.sh
      - run: ./check-links.sh
        allow_failure: {exit_codes: [2]}
```

### secrets

Grants secrets by name, on a job (for every step) or on a step. Each grant is a name, or `{name, env}` to also put the value in a variable.

- Each granted secret is a file in `$HOD_SECRETS`, readable only during the step, and with `env` also a variable, for that step only.
- Values are replaced by `***` in the logs, also when they are base64-, URL- or JSON-encoded. Values must be 8 bytes or more.
- There is no `secrets` in CEL: a value can't reach `env:`, `if:` or outputs.
- A step with secrets is never served from the step cache, and `cache:` on it is an error.
- On a server, a granted secret that isn't set, whose rule doesn't allow the run, or any secret on a fork's run, fails the job with reason `secret` before it starts.
- `hod local run` asks where each comes from: `--secret NAME=env:VAR`, `=file:PATH` or `=cmd:COMMAND`, or a prompt on a terminal.

Steps of a job share a container, so the job, not the step, is the boundary: put a step that uses a valuable secret in a job of its own.

```yaml
version: 0
on: [push]
jobs:
  build:
    image: node:22
    steps:
      - run: npm ci && npm run build
        files: [dist/]
  publish:
    needs: [build]
    image: node:22
    secrets: [NPM_TOKEN]
    steps:
      - run: npm publish --ignore-scripts
      - run: ./notify.sh
        secrets:
          - {name: SLACK, env: SLACK_TOKEN}
```

### identity

Gives a job's steps, or one step, short-lived OIDC tokens signed by the Hod server, which AWS, GCP, Azure and Vault can trust instead of a stored key. `identity: {audience: sts.amazonaws.com}` makes one token, named `token`; a list of `{name, audience}` makes several.

- Each token is a file in `/run/hod/identity/<name>`, refreshed while the step runs and masked in the logs. `$HOD_IDENTITY_TOKEN_FILE` is the first one's path.
- A step with a token is never cached. Runs from forks get none.
- `hod local run` signs no tokens: say where each comes from with `--identity NAME=cmd:COMMAND` or `=file:PATH`.
- What the token's claims are, and how to trust them, is in [OIDC identity](../self-hosting/oidc.md).

```yaml
version: 0
on: [push]
jobs:
  deploy:
    image: amazon/aws-cli:2.22.0
    identity: {audience: sts.amazonaws.com}
    env:
      AWS_ROLE_ARN: arn:aws:iam::123456789012:role/deploy
    steps:
      - run: |
          export AWS_WEB_IDENTITY_TOKEN_FILE="$HOD_IDENTITY_TOKEN_FILE"
          aws s3 sync dist/ s3://example-site/
```

## Steps

| Key | Type | Default | |
|---|---|---|---|
| `run` | string | | The script. One of `run` and `uses` |
| `uses` | component reference | | A step component ([Components](#components)) |
| `with` | map of templates | | The component's inputs |
| `name` | string | the script's first line | Shown in logs, the UI and the API |
| `id` | identifier | | Lets later steps read `steps.<id>.outputs` and `steps.<id>.result` |
| `dir` | path | the workspace | Working directory, relative to the workspace |
| `env` | map of templates | | Variables for this step, over the job's |
| `if` | expression (bool) | `true` | Whether the step runs |
| `cache` | `{inputs}` | | The step cache: skip the step when its inputs didn't change |
| `files` | list of paths | | Files or directories the step produces, passed to the jobs that need this one |
| `outputs` | map of types | | Typed values the step writes, one file each |
| `push` | list of ref globs | | Refs the step may push to |
| `timeout` | duration | the job's | How long the step may run ([`timeout`](#timeout)) |
| `allow_failure` | `true` or `{exit_codes}` | `false` | The step's failure doesn't fail the job |
| `secrets` | list of grants | the job's | Secrets for this step ([`secrets`](#secrets)) |
| `identity` | map or list | the job's | OIDC tokens for this step ([`identity`](#identity)) |

**`cache.inputs`** lists files and directories (with `*`, which stays within a directory, and `**`, which crosses them). When nothing the step depends on changed (those files, its script, its variables, the job's image, and the files it got from the jobs it needs), the step is skipped and its `files` and `outputs` are restored. A directory name covers everything under it, and `./src` is the same as `src`. A step with `push:`, `secrets:` or `identity:` can't be cached.

**`files`** are copied, when the job succeeds, into every job that directly `needs` it, at the same paths. A failed job keeps the ones that exist, to look at. Nothing else passes between jobs but `outputs`: each job starts from a fresh copy of the repository.

**`outputs`** declares typed values the step writes, one file each, in `$HOD_OUTPUTS/<name>`:

| Type | The file holds |
|---|---|
| `string` | Text; trailing newlines are dropped |
| `bool` | `true` or `false` |
| `int` | A decimal 64-bit integer |
| `list(string)` | A JSON array of strings |

The jobs that directly need this one read them as `jobs.<job>.outputs.<name>`, type-checked, in `if:`, `image:`, `env:`, services and steps; later steps of the same job read `steps.<id>.outputs.<name>`. Each value is at most 16 KiB, and a job's outputs at most 64 KiB: anything bigger belongs in `files`. A declared output the step didn't write fails the job with `missing_output`, and a value that isn't of its type with `bad_output`. Only a job that succeeded has outputs.

**`push`** lets the step push to refs that match its globs (full ref names, starting with `refs/`). Other steps can't push, pull request runs never can, and pushes made by Hod don't start runs. `.git` is read-only, so push a commit to a new ref rather than making it locally: `git push origin "HEAD:refs/tags/v$VERSION"`.

```yaml
version: 0
on:
  push:
    branches: [main]
jobs:
  plan:
    image: alpine:3.22
    steps:
      - id: version
        run: |
          ./scripts/version.sh > "$HOD_OUTPUTS/version"
          echo true > "$HOD_OUTPUTS/publish"
        outputs: {version: string, publish: bool}
      - run: echo "next version $VERSION"
        env:
          VERSION: ${{ steps.version.outputs.version }}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish
    image: alpine/git:2.47.2
    env:
      VERSION: ${{ jobs.plan.outputs.version }}
    steps:
      - name: build
        run: ./build.sh "$VERSION"
        cache:
          inputs: [src/, build.sh]
        files: [dist/]
      - name: tag
        run: git push origin "HEAD:refs/tags/v$VERSION"
        push: ["refs/tags/v*"]
```

## Job groups

A pipeline can keep its jobs in files under `.hod/jobs/` and only the wiring in `.hod/pipeline.yaml`. A job with `from:` is a **group**: its jobs come from one file, or a list of files, and are named `<group>/<job>`, even when there's only one.

```yaml file="<root>/examples/groups/.hod/pipeline.yaml"
```

```yaml file="<root>/examples/groups/.hod/jobs/test.yaml"
```

The run has the jobs `plan`, `lint/clippy`, `lint/fmt`, `lint/eslint`, `test/unit (1.90)`, `test/unit (1.91)`, `test/integration (1.90)`, `test/integration (1.91)` and `release/publish`.

- **The entry** sets only `from`, `needs`, `if` and `matrix`. Its `needs:` and `matrix:` apply to every job of the group, and its `if:` is ANDed into each job's own. Everything else is set on the jobs in the files: `image:` next to `from:` is an error that names the files.
- **Paths** start with `./`, are written from the repository root, and point at a `.yaml` or `.yml` file under `./.hod/jobs/` (subfolders allowed). A symlink must lead to a file under `.hod/jobs/` too. A path listed twice, a missing file and a file with no jobs are errors.
- **A group file** has one key, `jobs:`. Its jobs take every job key but `from` (groups don't nest) and `uses` (call templates from `.hod/pipeline.yaml`); step components work as anywhere else. A job name used in two files of one group is an error.
- **Short names:** inside a group's files, a job names the others in its group by their short names, in `needs:` and in expressions: `jobs.unit.outputs.has_tests` in the example means `test/unit`. Other jobs go by their full names: `needs: [plan]`, `needs: [test/unit]`, `jobs["test/unit"].result`. Needing a job outside the group whose name a job inside also has is an error: rename one of them.
- **Needing a group**, as `release` does, waits for all of its jobs. A job inside a matrix group that needs a sibling waits for every instance of it.
- **One file in several groups**, each with its own `if:`, `needs:` or `matrix:`, gives each group its own copies of the jobs (`lint-pr/clippy`, `lint-main/clippy`). An error in the file is reported once.
- A group takes no inputs and reads what any job reads: `event`, `vars`, its `matrix`, and the jobs it needs. For arguments, write a template ([Components](#components)).
- `hod plan` shows each job's file (`from ./.hod/jobs/test.yaml`), `hod logs --job test` shows the log of every job of the group, and `hod schema jobs` prints the group files' JSON Schema ([Editor support](../start/editor.md)).

## Components

`uses:` runs a component: on a step, a step component; on a job, a template that expands into jobs when the pipeline compiles. A reference is a path in the repository (`./.hod/components/<name>`) or a published component (`hod/setup-go@v1`, `registry.example.com/ci/tool@2`), pinned in [`hod.lock`](./lock.md) by `hod component update`.

- **Step components** take their inputs in `with:` and declare their outputs, which a step with an `id:` reads as `steps.<id>.outputs.<name>`. A component runs in a container of its own (`runs: container`, the default) or inside the job (`runs: job`), and declares the secrets and hosts it needs; the step must grant them.
- **Templates** are a `component.yaml` with `jobs:` and typed inputs. The job that uses one takes `uses`, `with`, `needs`, `if`, `matrix` and `secrets` (mapping the template's secret names to yours), and becomes the template's jobs, named `<job>/<template job>` even when there's only one. Inside the template, a job names its siblings by their short names, in `needs:` and in expressions (`jobs.build.outputs.version`). `hod plan --expand` shows every job they make.
- `hod component init <dir>` writes a skeleton, and `hod component test <dir>` runs the examples in its `component.yaml`.

A step component's `component.yaml`, which posts to a chat webhook:

```yaml file="<root>/examples/components/notify/component.yaml"
```

A template for a Rust service:

```yaml file="<root>/examples/templates/rust-service/component.yaml"
```

Which published components a server allows, and how they are verified, is in [Components](../self-hosting/components.md).

## Limits

| | |
|---|---|
| Patterns in `changed()` | 10 |
| Matrix instances per job | 256 |
| Jobs per pipeline, after matrices | 512 |
| Group files per pipeline | 64 |
| One group file | 1 MiB |
| Attempts one `retry:` rule adds | 10 |
| One output's value | 16 KiB |
| A job's outputs | 64 KiB |
| A secret's value | at least 8 bytes |
| A job's `timeout:` without one | 6 hours (the server's `HOD_JOB_TIMEOUT`) |
| A service's readiness | 60 seconds, unless `ready: {timeout}` |

## Not in v0 yet

These keys fail with `not supported in v0 yet`:

- at the top level: `inputs`, `registries`;
- in `on:`: `manual`, `api`;
- on a job: `environment`, `resources`, `checkout`, `post`;
- on a step: `reports`, `annotate`, `image`.

Also not built yet: `paths` filters in `on:` (use `changed()` in `if:`), matrices built from a job's outputs, and services for a single step.
