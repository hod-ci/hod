# Getting started with `kiln local run`

Kiln is a CI/CD system in early development. Its server isn't ready for other people yet, but the `kiln` command line already runs Kiln pipelines on your machine, in Docker, with the same engine the server uses. This guide is for the first people trying the pipeline format: write a `.kiln/pipeline.yaml` for a project of yours, run it, and tell us what was hard to express ([Feedback](#feedback)).

The format is version 0. It will change, partly because of what you tell us.

## Install

You need:

- **Linux**, on x86_64 or arm64. There are no macOS or Windows binaries yet.
- **Docker**, running, and usable by your user (`docker ps` works without sudo).
- **git**. Projects don't have to be git repositories, but `kiln local run` uses git for its defaults: the branch, the commit, and the changed files for `--base`.
- **A GitHub account with access to [itayporezky/kiln](https://github.com/itayporezky/kiln)**. The repository is private for now, so downloads need you to be logged in.

With the [GitHub CLI](https://cli.github.com) logged in (`gh auth login`):

```sh
gh release download -R itayporezky/kiln -p install.sh -O - | sh
```

Without it, use a token that can read the repository (a fine-grained token with read access to its contents, or a classic one with `repo`) and curl:

```sh
export GITHUB_TOKEN=<token>
curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" -H 'Accept: application/vnd.github.raw' \
  https://api.github.com/repos/itayporezky/kiln/contents/install.sh | sh
```

`install.sh` downloads the newest release for your machine, checks its SHA-256 against the release's `SHA256SUMS`, and puts `kiln` in `~/.local/bin`. It says so if that directory isn't on your `PATH`. `KILN_VERSION=0.0.1-alpha.1` installs a given version, and `KILN_INSTALL_DIR` puts it elsewhere. Run it again to update.

```sh
kiln version
```

The binaries are static, so they run on any Linux distribution.

## A first pipeline

A pipeline lives in `.kiln/pipeline.yaml` at the root of your project. The smallest one:

```yaml
version: 0
on: [push]
jobs:
  hello:
    image: alpine:3.22
    steps:
      - run: echo "hello from $KILN_JOB at $KILN_SHA"
```

Every job names the container image it runs in. There's no default "runner VM" with tools preinstalled: pick an image that has your toolchain (`node:22`, `golang:1.23`, `rust:1.90`, `python:3.13`). Steps run in order in one container, with `bash -eo pipefail` if the image has bash, else `sh -e`. The job starts in `/workspace`, which holds a copy of your project.

```sh
kiln validate   # compile the pipeline and report every problem with file:line:col
kiln plan       # what would run for a push to the current branch, and why
kiln local run  # run it, in Docker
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

- **`on`** says which events a forge would start runs for: pushes to `main` and tags starting with `v`, and pull requests. Schedules aren't here: they are created on the server (`kiln schedule create nightly --cron 'H 3 * * *'`), and every pipeline runs on its project's schedules. `kiln local run` runs your jobs whatever `on` says, so you can try any event; `kiln plan` shows whether it would trigger.
- **`vars`** are named [CEL](https://cel.dev) expressions, computed once per run, that other expressions read as `vars.<name>`.
- **`if`** on a job or a step is a CEL expression. Every expression is type-checked when the pipeline is compiled, so a typo in a field name is an error from `kiln validate`, not a job that silently never runs. Quote expressions that start with `!` or contain `: ` (YAML would read them otherwise).
- **`needs`** orders jobs. A job runs when every job it needs succeeded, and is skipped otherwise, unless its `if` reads their results (`if: jobs.test.result == "failure"` runs a job when `test` failed). Jobs without `needs` between them run at the same time.
- **`files`** on a step lists files or directories it produces. When the job succeeds, they are copied into every job that directly `needs` it, at the same paths. A job that fails keeps the ones that exist, so you can look at what it left behind. Besides `outputs` (below), nothing else passes between jobs: each job starts from a fresh copy of your project.
- **`outputs`** on a step declares typed values it writes, one file each in `$KILN_OUTPUTS`: `outputs: {version: string, publish: bool}` with `echo 1.2.0 > "$KILN_OUTPUTS/version"`. Jobs that directly `needs` it read them as `jobs.<job>.outputs.<name>`, type-checked, in `if:` and `${{ }}`. The types are `string` (trailing newlines dropped), `bool`, `int` and `list(string)` (a JSON array); each output is at most 16 KiB, so anything bigger goes in `files`.
- **`secrets`** on a step (or a job, for every step) grants it secrets by name: `secrets: [NPM_TOKEN, {name: SLACK, env: SLACK_TOKEN}]`. Each is a file in `$KILN_SECRETS`, and with `env` also a variable, for that step only; its value is `***` in the logs (also base64-, URL- or JSON-encoded), and the step is never cached. Values must be 8 bytes or more. `kiln local run` asks where each comes from: `--secret NPM_TOKEN=env:NPM_TOKEN`, `=file:PATH` or `=cmd:"op read op://ci/npm/token"`, or prompts on a terminal.
- **`identity`** on a step (or a job) gives it a short-lived OIDC token signed by the Kiln server, for clouds and Vault to trust instead of a stored key: `identity: {audience: sts.amazonaws.com}`, or a list of `{name, audience}` for several. Each token is a file in `/run/kiln/identity/<name>` (`token` by default), refreshed while the step runs and masked in the logs; `$KILN_IDENTITY_TOKEN_FILE` is the first. Fork pull requests get none, and the step is never cached. `kiln local run` signs no tokens: say where each one comes from with `--identity token=cmd:"vault print token"` or `=file:PATH`.
- **`env`** sets environment variables, on a job or a step. `${{ ... }}` is a CEL expression whose value is put into the variable. Values from the event reach scripts only through variables like this, never pasted into the script, so a branch name can't inject shell code.
- **`cache: [npm]`** on a job keeps npm's download cache between runs. Presets exist for `npm`, `pip`, `go` and `rust` (`kiln plan --expand` shows what one becomes). Your own: `cache: [{paths: [$HOME/.m2/repository], key_files: [pom.xml]}]`; paths are expanded in the job's shell, so `$HOME` is the container's.
- **`cache.inputs`** on a step is the step cache: when nothing the step depends on changed (the files matching the inputs, its script, env, image, and the files it got from needed jobs), the step is skipped and its declared files are restored. Use it on steps whose result only depends on those inputs.

### Common conditions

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

`changed()` takes up to ten string patterns, with the same rules as `cache.inputs`: `*` stays within a directory, `**` crosses directories, a directory name (`docs`) covers everything under it, and `./src` is the same as `src`. When Kiln doesn't know what changed (tags, manual and scheduled runs, `kiln local run` without `--changed`), `changed()` is true, so the work runs.

### Values Kiln gives you

In expressions (`if:`, `vars`, `${{ }}`) the event is `event`, and in every step's environment Kiln sets the variables in the last column:

| Event field | Example | Environment variable |
|---|---|---|
| `event.type` | `"push"`, `"pull_request"`, `"tag"`, `"manual"`, `"schedule"` | `KILN_EVENT` |
| `event.ref` | `"refs/heads/main"` | `KILN_REF` |
| `event.sha` | `"3f9c2a1…"` | `KILN_SHA` |
| `event.short_sha` | `"3f9c2a1"` | |
| `event.branch` | `"main"` (pushes, scheduled runs, and manual runs on a branch) | `KILN_BRANCH` |
| `event.is_default_branch` | `true` for a push to the default branch | |
| `event.tag` | `"v1.2.0"` (tags only) | `KILN_TAG` |
| `event.name` | `"nightly"`: the schedule's name (scheduled runs only) | `KILN_SCHEDULE` |
| `event.semver` | set for version tags: `prefix`, `major`, `minor`, `patch`, `prerelease`, `build`, `version` (`"1.2.0-rc.1"`, without `v` or prefix) | |
| `event.before_sha` | the commit before a push | |
| `event.changed_files` | `["src/app.ts"]` | |
| `event.commit_messages` | the pushed commits' messages | |
| `event.repository` | `full_name`, `default_branch`, `forge` | |
| `event.actor` | `login` | |
| `event.pull_request` | set for pull requests: `number`, `title`, `base_branch`, `head_branch`, `from_fork`, `draft`, `labels` | `KILN_BASE_BRANCH` (`base_branch`) |

Steps also get `CI=true`, `KILN=true`, `KILN_JOB`, `KILN_RUN_ID`, `KILN_RUN_ATTEMPT`, `KILN_WORKSPACE`, `KILN_OUTPUTS` (the directory a step writes its `outputs` to) `KILN_SECRETS` (the directory holding the step's granted secrets, one file each) and, for a step granted `identity`, `KILN_IDENTITY_TOKEN_FILE`. Kiln's own variables (`KILN` and the `KILN_*` names in this section) can't be set in `env:`; other names, such as `KILN_SERVER` for a job that calls `kiln`, can.

## Running it

```sh
kiln local run                                  # a push to the current branch
kiln local run --event pull_request --base main # changed files since HEAD left main, as the server lists them
kiln local run --event tag --ref v1.2.0         # a tag
kiln local run --event manual                   # a manual run, as `kiln run trigger` would start on a server
kiln local run --event schedule --schedule nightly # a run of the nightly schedule
kiln local run --changed docs/a.md,docs/b.md    # say which files changed
kiln local run --job build                      # only build and the jobs it needs
kiln local run -j 2                             # at most two jobs at once (default: CPUs, up to 4)
kiln local run --no-cache                       # run every step: ignore the step cache
kiln local run --files out                      # copy each job's files into out/<job>/ (out/ in .gitignore)
kiln local run --keep-workspaces                # keep the jobs' workspaces, to look around after
kiln local run --secret NPM_TOKEN=env:NPM_TOKEN # where a granted secret comes from
kiln local run --identity token=file:token.jwt  # where an identity token comes from
```

`kiln plan` takes the same event flags and prints, without running anything, which jobs and steps would run and why the others wouldn't. Both also take `--event-file event.json` (a `kiln.v1.Event` in proto JSON) and `--file` for a pipeline somewhere other than `.kiln/pipeline.yaml`. `kiln validate -o json` prints the compiled pipeline as JSON.

**What a job sees.** When the run starts, Kiln copies your project once: tracked files and untracked files that aren't ignored by `.gitignore`, as they are on disk, so uncommitted changes are tested. Ignored files (`node_modules/`, `target/`) are left out. Every job starts from that copy, so editing files while a run goes on doesn't affect it. The repository's `.git` is copied too and mounted read-only, so `git describe` and `git log` work in steps.

**Docker in a job.** `docker: true` on a job gives it its own Docker daemon, in a privileged container next to the job's. Steps can `docker build`, `docker run` and `docker compose up` without touching your machine's Docker:

```yaml
version: 0
on: [push]
jobs:
  image:
    image: docker:29-cli
    docker: true
    steps:
      - run: docker build -t app .
```

**Logs** are printed as the run goes, prefixed with the job's name, and kept in `~/.cache/kiln/runs/<run>/logs/<job>/`, one file per step. The last 20 runs are kept. The step cache and dependency caches are in `~/.cache/kiln` too; `KILN_CACHE_DIR` moves all of it. Kiln also keeps its compiled CEL checker there (`KILN_CELCHECK_CACHE` moves just that); unused copies are deleted after a week.

## Troubleshooting

- **"Docker isn't available"**: start Docker, and check that `docker ps` works as your user (add yourself to the `docker` group, then log in again).
- **Steps can't reach the internet** (`npm ci` or `apt-get` hang or can't resolve names): Docker's default bridge network doesn't work on some machines. Try `kiln local run --network host`.
- **A step can't find a tool**: the job's image doesn't have it. Pick an image that does, or install it in a step.
- **Files are owned by root afterwards**: they aren't in your project; jobs work on a copy. Only `--files` copies files back, owned by you.
- **`not supported in v0 yet`**: the key is part of the design but not built yet (`uses`, `environment`, `checkout`, `reports` and others). Tell us which ones you missed.
- **A step was skipped as `(cached)`** when you didn't expect it: its inputs didn't change. `--no-cache` runs everything.

## Coming from GitHub Actions

Kiln looks like GitHub Actions on purpose, but it isn't compatible with it, and there's no converter. The main differences: each job names an image instead of a runner VM, the checkout is automatic, expressions are CEL, and caching and artifacts are keys of a step or job instead of actions.

| GitHub Actions | Kiln |
|---|---|
| `on: push: branches: [main]` | the same |
| `on: pull_request:` | `pull_request: {}` |
| `runs-on: ubuntu-latest` | `image: <an image with your tools>` |
| `uses: actions/checkout@v4` | nothing: every job starts with a copy of the repository |
| `uses: actions/setup-go@v5` with `go-version` | `image: golang:1.23` |
| `uses: actions/cache@v4` with `path` and `key: ...hashFiles(...)` | `cache: [go]`, or `cache: [{paths: [...], key_files: [...]}]` |
| (nothing) | `cache.inputs` on a step: skip it when its inputs didn't change |
| `actions/upload-artifact` and `download-artifact` | `files:` on a step; jobs that `needs` it get them |
| `needs: [test]` | the same |
| `env:` | the same, on jobs and steps |
| `working-directory: web` | `dir: web` |
| `if: github.event_name == 'push'` | `if: event.type == "push"` |
| `startsWith(github.ref, 'refs/heads/release/')` | `event.branch.startsWith("release/")` |
| `contains(github.event.pull_request.labels.*.name, 'ci')` | `"ci" in event.pull_request.labels` |
| `${{ github.sha }}` in `run:` | `"$KILN_SHA"` in the script; other values through `env: {TITLE: "${{ event.pull_request.title }}"}`, then `"$TITLE"` |
| `GITHUB_SHA`, `GITHUB_REF`, `GITHUB_REF_NAME` | `KILN_SHA`, `KILN_REF`, `KILN_BRANCH` or `KILN_TAG` |
| `github.base_ref`, `GITHUB_BASE_REF` | `event.pull_request.base_branch`, `KILN_BASE_BRANCH` |
| `dorny/paths-filter` | `changed("src/**", "go.mod")` |
| `needs.build.result == 'failure'` | `jobs.build.result == "failure"` |
| `strategy: {matrix: {os: [a, b]}, fail-fast: false}` | `matrix: {os: [a, b]}` (`fail_fast` is off unless set); several entries are a list: `matrix: [{os: [a]}, {os: [b], go: ['1.23']}]` |
| `strategy.matrix.include` / `exclude` | another entry of the `matrix:` list |
| `${{ matrix.os }}` | the same, as a string |
| a gate job such as `alls-green` for branch protection | require the `kiln (pull_request)` status |
| `services: {postgres: {image: postgres:16, ports: [...]}}` | `services: {postgres: {image: postgres:16}}`; steps reach it at `localhost` or `postgres` |
| `${{ secrets.SLACK_TOKEN }}` | `secrets: [{name: SLACK_TOKEN, env: SLACK_TOKEN}]` on the step |
| `permissions: id-token: write` and a cloud's login action | `identity: {audience: sts.amazonaws.com}`, then the cloud's CLI with `$KILN_IDENTITY_TOKEN_FILE` |
| `timeout-minutes: 30` | `timeout: 30m` |
| `continue-on-error: true` | `allow_failure: true` |
| `concurrency: {group: ..., cancel-in-progress: true}` | `concurrency: {group: ..., policy: cancel_other}` |
| `on: schedule: - cron: ...` | `kiln schedule create nightly --cron '...'` on the server |
| job `outputs:` from `$GITHUB_OUTPUT` | `outputs: {version: string}` on a step, written to `$KILN_OUTPUTS/version` |
| a step's `uses:` of a third-party action | a component: `uses: ./.kiln/components/<name>` or a published one such as `kiln/setup-go@v1` ([components.md](../design/components.md)) |
| a reusable workflow (`uses: org/repo/.github/workflows/x.yml@v1` on a job) | a template: `uses:` on the job, `with:` for its inputs, `secrets: {its_name: YOUR_SECRET}` ([components.md](../design/components.md), section 9) |
| `environment:` | not in v0 yet |

The workflow in [docs/examples/github-ci.yml](examples/github-ci.yml), without its deploy environment (not in v0 yet), becomes:

```yaml
version: 0

on:
  push:
    branches: [main, "release/*"]
  pull_request: {}

vars:
  is_deploy: event.type == "push" && (event.branch == "main" || event.branch.startsWith("release/"))

jobs:
  test:
    matrix: {go: ["1.22", "1.23"]}
    image: golang:${{ matrix.go }}
    cache: [go]
    services:
      postgres:
        image: postgres:16
        env: {POSTGRES_PASSWORD: test}
    steps:
      - run: go test ./...
        env:
          DATABASE_URL: postgres://postgres:test@localhost:5432/postgres

  lint:
    image: golangci/golangci-lint:v1.61
    cache: [go]
    steps:
      - run: golangci-lint run

  build:
    needs: [test, lint]
    image: golang:1.23
    cache: [go]
    steps:
      - run: go build -o dist/app ./cmd/app
        files: [dist/]

  deploy:
    needs: [build]
    if: vars.is_deploy
    image: amazon/aws-cli:2.22.0
    identity: {audience: sts.amazonaws.com}   # no stored AWS key
    env:
      AWS_ROLE_ARN: arn:aws:iam::123456789012:role/deploy
      AWS_REGION: us-east-1
    steps:
      - run: |
          export AWS_WEB_IDENTITY_TOKEN_FILE="$KILN_IDENTITY_TOKEN_FILE"
          ./scripts/deploy.sh "$SHA"
        secrets: [{name: SLACK_TOKEN, env: SLACK_TOKEN}]
        env:
          SHA: ${{ event.sha }}
```

[docs/examples/kiln-pipeline.yaml](examples/kiln-pipeline.yaml) shows where the format is going: it also uses `environment:`, which v0 doesn't have yet.

## Feedback

The pipeline format is the thing that's hardest to change later, so this is the feedback we want most:

- what you tried to express and couldn't, or could only awkwardly;
- what you wrote, and what was confusing about it: an error message, a key's name, how CEL works;
- what you expected `kiln local run` to do and what it did.

Open an issue with the **Pipeline format** template on [itayporezky/kiln](https://github.com/itayporezky/kiln/issues/new/choose). Pasting your pipeline helps most. Bugs in `kiln` itself are welcome too.

More detail: [the pipeline format's design](../design/pipeline-format.md) and [how jobs run](../design/execution.md).
