# Pipeline Format

The design of Hod's pipeline format. Each section says what we chose, why, and what we rejected. This doc keeps evolving; the ADRs in [`design/adr/`](adr/) record each decision as it was made. What v0 builds today is marked; a key from this design that v0 doesn't have yet fails with "not supported in v0 yet". Worked examples live in [`docs/examples/`](../docs/examples/):

| File | What it shows |
|---|---|
| `hod-pipeline.yaml` / `github-ci.yml` | A typical Go service (test, lint, build, deploy) in Hod and in GitHub Actions |
| `hod-pipeline-advanced.yaml` / `github-ci-advanced.yml` | Cross-platform CLI, npm and Maven publishing, multi-arch image |
| `hod-pipeline-outputs.yaml` | Typed outputs: a `plan` job decides, the jobs after it read the answer (section 15) |
| `hod-pipeline-secrets.yaml` | Secrets and the job boundary: build without secrets, publish in a job of its own, deploy with an OIDC identity (section 16) |

---

## Summary

1. **YAML in a GitHub-like shape**, with strict validation.
2. **CEL is the expression language.** Expressions are type-checked when the pipeline compiles.
3. **Expression values reach scripts only through env vars**, never pasted into `run:` text.
4. **Every job's environment is explicit** (`image:`), never a hidden giant runner.
5. **`runs-on` picks where; runner pools decide how.** The executor is not a pipeline concern.
6. **Checkout is automatic; toolchains come from the image or from setup components.**
7. **Core primitives plus first-party components.** Shorthands exist only for data presets (`cache:`, `annotate:`); anything that runs code is an explicit `uses:`.
8. **Local runs share the server's code.** No execution logic lives only in the server.
9. **No GitHub Actions compatibility and no converter.** Hod does not run GitHub actions or import GitHub workflows.
10. **Hod components are the reuse mechanism:** typed step components (OCI images) and template components (expanded at compile time). Hod maintains popular ones in `components/` in the Hod repo.
11. **Matrices expand at compile time** into one job per combination of values, named `test (linux, 1.22)`.
12. **Concurrency groups** run a group's runs or jobs one at a time, across the org; a new push to a pull request supersedes its older runs by default.
13. **Failure handling:** `timeout:` on jobs and steps (6 h for a job by default), `retry:` rules on jobs, and `allow_failure:` on jobs and steps.
14. **Service containers** run beside a job and share its network namespace.
15. **Outputs are typed values** a step writes to `$HOD_OUTPUTS/<name>` and the jobs that need it read as `jobs.<job>.outputs.<name>`; files between jobs are `files:`.
16. **Secrets are granted per step** (`secrets:`, or on the job for every step) and arrive as files in `$HOD_SECRETS`, optionally also as a variable.
17. **Job groups** split a pipeline over files: a job with `from:` takes its jobs from files under `.hod/jobs/`, named `<group>/<job>`.

---

## 1. YAML in a GitHub-like shape

Pipelines are YAML at `.hod/pipeline.yaml`, with a top-level `version:`. The keys follow GitHub Actions where the meaning is the same (`on`, `jobs`, `steps`, `needs`, `runs-on`, `matrix`, `services`, `env`, and later `environment`) so people moving from GitHub feel at home.

- **Strict schema.** Unknown keys are errors, not silently ignored. A typo like `default:` for `defaults:` fails validation instead of doing nothing.
- **Errors point at file, line and column.**
- **`version: 0`** is required, and is the only version.

**Triggers (`on:`)** say which forge events start runs: a list (`on: [push, pull_request]`) or a mapping with filters.

```yaml
on:
  push:
    branches: [main, "release/*"]   # pushes to these branches
    tags: ["v*"]                    # and tags matching these
  pull_request:
    branches: [main]                # pull requests into these base branches
```

- Patterns are globs on the name (Go's `path.Match`: `*` doesn't cross `/`).
- `push` without filters fires for every branch and tag. With filters, a branch push needs `branches` to match and a tag needs `tags` to: `push: {tags: ["v*"]}` alone starts no branch runs.
- `pull_request` without filters fires for every pull request; `branches` filters by the base branch. Fork pull requests don't run yet ([forges.md](forges.md)).
- Manual runs (`hod run trigger`) and scheduled runs ([scheduling.md](scheduling.md)) always fire, whatever `on:` says. `hod local run` runs whatever `on:` says; `hod plan` says whether it would fire.
- **Not yet:** `paths` and `paths-ignore` filters (use `changed()` in `if:`, section 2), pull request `types`, and `manual` and `api` triggers with typed inputs.

**Steps** have `run` (a script, run with `bash -eo pipefail` where the environment has bash, else `sh -e`), `name` (shown in logs and the API), `dir` (the working directory, relative to the workspace), `env`, `if`, and the keys of the sections below: `cache`, `files`, `outputs`, `push`, `timeout`, `allow_failure`, `secrets` and `identity`.

**Why:** familiarity lowers the cost of switching. The common complaints about GitHub Actions are about the expression language, silent misconfiguration and untestable logic, not about YAML's shape (see [Dan Manges, "Solving the Pain that is CI/CD"](https://www.dan-manges.com/blog/solving-the-pain-that-is-ci-cd) and [WarpBuild, "GitHub Actions challenges"](https://warpbuild.com/blog/github-actions-challenges)).

## 2. CEL is the expression language

Conditions and computed values use [CEL](https://github.com/cel-expr/cel-spec), with the `strings` and `bindings` extensions enabled. cel-go's checker (compiled to WebAssembly) type-checks expressions and cel-rust evaluates them ([ADR-0002](adr/0002-cel-expressions.md)).

- `if:` and `vars:` are always CEL and need no wrapper. Other fields use `${{ ... }}`.
- `vars:` holds named expressions that can be reused anywhere (`vars.is_release`).
- Contexts (`event`, `jobs`, `matrix`, `vars`) are declared as protobuf types, so expressions are **type-checked when the pipeline compiles**, not when a job runs. A typo like `event.pul_request` fails before anything starts.
- The IR stores each expression's source and checked result type.
- `jobs.<name>` is only available in jobs that list `<name>` in `needs`; anything else is a compile error. Vars can't read `jobs`, since they are evaluated before any job runs.
- A message field that isn't set, such as `event.pull_request` on a push, is absent: `has(event.pull_request)` is false and reading it without `has()` is an evaluation error.
- **Hod works out some event fields** so pipelines don't parse strings: `event.short_sha`, `event.is_default_branch`, and `event.semver` for tags that are semantic versions (an optional prefix ending in `/` or `@`, an optional `v`, then strict semver; `api/v1.2.0` has `prefix` `"api/"`). They are facts about the event; what counts as a release stays in the pipeline. Research: [builtins.md](research/builtins.md).
- **`changed("proto/**", "buf.yaml")`** is true when a changed file matches one of up to ten patterns (the rules of `cache.inputs`), and when Hod doesn't know what changed (no changed files: tags, manual and scheduled runs). Its arguments must be string literals, so bad patterns are compile errors. cel-go only declares it; cel-rust implements it.
- Expressions with too high an estimated cost (over 1,000,000 cel-go cost units, assuming lists and maps of up to 10,000 items and strings up to 64 KiB) are rejected at compile time, and evaluation is bounded at run time (1,000,000 loop iterations, 250 ms), so untrusted PR configs can be evaluated safely on the server.
- **Quote expressions that contain `: ` or start with `{`, `[` or `!`.** YAML reads them as syntax otherwise; the ternary `a ? "x" : "y"` is the common case. Use single quotes so CEL's double-quoted strings stay as they are: `'${{ vars.ok ? "x" : "y" }}'`.

**Why CEL:**
- The IR is protobuf, and CEL type-checks against proto messages natively.
- It has a spec and conformance tests, so the TypeScript SDK and the UI can evaluate expressions the same way the server does (for example, previewing whether a job would run). Type checking happens only on the server and in the CLI.
- It is guaranteed to terminate and has no side effects.
- It is already the policy language in Kubernetes, Envoy, Kyverno and Google Cloud.

**Rejected:**
- **GitHub's `${{ }}` language:** a one-off syntax with no real ternary, no list operations and no ahead-of-time type checking.
- **expr-lang:** nicer syntax, but Go-only, no spec, and a second type model next to the proto IR.
- **Starlark or a full language inside YAML:** too much power for conditions. Real logic belongs in the TypeScript SDK.

**Known costs:** strict numeric types, no string interpolation (`"pr-" + string(n)`), and unfamiliar macro syntax (`list.exists(x, ...)`). We offset these with the extensions, good error messages and editor support.

## 3. Values reach scripts only through env vars

`${{ }}` is not allowed inside `run:` text. Values are passed with `env:` and read as shell variables.

```yaml
- run: ./scripts/deploy.sh "$SHA"
  env:
    SHA: ${{ event.sha }}
```

**Why:** pasting expression results into shell text is the main script-injection hole in GitHub Actions (for example, a PR title containing shell code).

## 4. Every job's environment is explicit

Jobs (or steps) declare `image:`. There is no implicit, many-gigabyte runner image like GitHub's `ubuntu-latest`.

"Image" means the environment native to the job's platform, and the pool's executor decides how it runs (section 5):

| Platform | Image type | Example |
|---|---|---|
| Linux | Linux container image | `golang:1.23` |
| Windows | Windows container image | `golang:1.23-windowsservercore-ltsc2022` |
| macOS | macOS VM image (Tart), distributed through OCI registries | `ghcr.io/cirruslabs/macos-sequoia-xcode:16` |

Notes on the non-Linux platforms:
- **macOS has no containers of its own.** Docker on a Mac runs *Linux* containers in a Linux VM. Anything that needs Xcode, Apple SDKs, signing or simulators runs in a macOS VM or directly on the machine. macOS VM images are tens of GB, take seconds to boot, and Apple's license limits each Mac to 2 macOS VMs (verify before relying on it).
- **Windows containers are real** (Server Core, Nano Server), but large. With process isolation the image's Windows version must match the host's; Hyper-V isolation relaxes that at a cost.

- When a job has no `image:`, it runs in its runner's **default image** (`--default-image`, `debian:12-slim` by default), or on the host for `runs-on: [macos]` or `[windows]`. Later, pool default images: small (git, curl, a shell), versioned, and not an everything-image.
- **Not yet:** the resolved image digest shown for every run in the UI and in `hod plan`, and an org policy, `require_image: true`, that makes `image:` mandatory.

**Why:** an image pinned by digest is byte-for-byte the same in CI and on a laptop. This is the thing `act` can never offer for GitHub workflows, because GitHub's runner image is huge, changes weekly and has no versioned contract.

## 5. `runs-on` picks where; runner pools decide how

Pipelines select runners with `runs-on` labels, as in GitHub. They never name an executor.

**Today** a runner's pool comes from its registration token, and the executor from the job: a job with an `image:` runs in a container (the `docker` CLI), and one without on the host, or in the runner's default image on Linux. **The design:** runner pools are declared once in the org config repo, and each pool declares its executor:

```yaml
pools:
  linux:     { labels: [linux, amd64],     executor: container, default_image: hod/base:1 }
  windows:   { labels: [windows, amd64],   executor: container }   # Windows containers
  mac:       { labels: [macos, arm64],     executor: vm }          # macOS VMs via Tart
  mac-minis: { labels: [macos, bare],      executor: host }        # fallback: no image, setup components only
  untrusted: { labels: [linux, untrusted], executor: microvm }
```

| Executor | Runs | `image:` |
|---|---|---|
| `container` | Linux or Windows containers | required or pool default |
| `kubernetes` | one pod per job | required or pool default |
| `microvm` | Firecracker VM (untrusted builds) | required or pool default |
| `vm` | macOS VMs (Tart) | macOS VM image |
| `host` | directly on the machine, per-job sandboxed tool prefix | not allowed; use setup components |

The control plane:
1. Matches `runs-on` labels to a pool.
2. Checks at compile time that the image's OS and type match the pool. For example, a Linux image on the `mac` pool fails before the run starts:
   `job cli (os=macos): image golang:1.23 is linux/arm64, pool "mac" runs macOS VM images`
3. Without `image:`, uses the pool's default image if it has one, or runs directly on host pools.
4. Routes fork PRs to the untrusted pool regardless of what the YAML says. (Until then, fork PRs don't run at all.)

The `host` executor is a fallback for teams with plain Mac or Windows machines who don't want to manage images. It gives up the reproducibility of section 4, so the UI marks host-executor runs.

`hod local run` maps `runs-on` to the local machine: on a Mac, `macos` jobs run directly and Linux jobs run in Docker.

**Why:** platform teams can change infrastructure (Docker to Firecracker, new Mac hosts) without touching any pipeline, and security routing is enforced centrally.

## 6. Automatic checkout; toolchains from images or setup components

**Checkout is automatic.** The source at the run's commit is an input of every job, a shallow clone with `.git` read-only. Options and an opt-out are planned (not in v0 yet):

```yaml
checkout: false                              # jobs that don't need code
checkout: { depth: 0, submodules: true, lfs: true }
```

**Toolchains come from the image**, and later from first-party setup components (section 10, not built yet):

```yaml
steps:
  - uses: hod/setup-go@v1
    with: { version-file: go.mod }    # read the version from the repo
  - uses: hod/setup-node@v2
    with: { version-file: .nvmrc }
```

- Setup components read versions from repo files, download the toolchain (cached by tool, version, OS and architecture), and add it to `PATH` for later steps through the job environment interface (section 10).
- If the image already has the requested version, the component does nothing.
- On host executors they install into a per-job sandboxed prefix, not globally. On macOS they ship as native binaries.
- **Setup components are early-roadmap.** macOS and Windows jobs and teams moving from GitHub need them.

**Pushing back is a step grant.** A step that pushes (a release tag, a version bump) names the refs it may update:

```yaml
- run: git push origin "HEAD:refs/tags/v$VERSION"
  push: ["refs/tags/v*"]
```

- Only that step can push, and only to refs matching the patterns (globs on full ref names, which must start with `refs/`). Other steps' `git push` fails.
- Pull request runs never get the grant; `hod plan` says so.
- A step with `push:` is never served from the step cache: it has side effects.
- Pushes made by Hod don't start runs, tags included (GitHub's loop guard). [ADR-0014](adr/0014-git-through-the-server.md) has the details.
- `.git` is read-only in jobs, so push a commit to a new ref (`HEAD:refs/tags/v1.2.0`, a lightweight tag) rather than creating it locally first. A grant can't delete refs.

## 7. Core primitives, first-party components, data-only shorthands

GitHub's `setup-*` actions do much more than install a binary: they cache dependencies, register problem matchers, write registry auth, import signing keys and set up image builds. Hod splits this into three layers.

**Rule: shorthands only for data presets. Anything that runs code is an explicit `uses:`**, so the YAML always shows what executes in a job.

### Core primitives (only the engine or runner can provide these)

| Primitive | Pipeline syntax |
|---|---|
| Checkout | automatic (`checkout:` options later) |
| Step cache: skip a step on a content hash hit | `cache.inputs`, `files:` (see [ARCHITECTURE.md](../ARCHITECTURE.md#caching)) |
| Dependency cache: restore folders so a step runs faster | `cache:` (paths and key files, or presets) |
| Secrets and OIDC identity, granted per step ([secrets.md](secrets.md)) | `secrets:`, `identity: { audience: ... }` |
| Test results and static-analysis reports (not yet) | `reports:` (JUnit, `go test -json`, SARIF) |
| Annotations in the UI and on the forge PR (not yet) | from `reports:` and `annotate:` |
| Docker daemon for the job | `docker: true` (a daemon per job, [ADR-0012](adr/0012-docker-in-jobs.md)) |
| Image and executor | `image:`, `runs-on` (section 5) |
| Interfaces for components (not yet) | job environment, cache, post steps (section 10) |

The step cache and the dependency cache are different features and look different in YAML: the step cache skips work, the dependency cache only speeds it up.

### Shorthands for data presets

Presets are small data files. No code runs; the core applies them. `hod plan --expand` and the UI show what each shorthand became. They will be published from `components/` in the Hod repo as OCI artifacts, with versions pinned in `hod.lock`; until then the cache presets are built into Hod (`crates/hod-pipeline/presets/`) with the origin `hod/presets/cache/<name>@builtin`, and moving them won't change the YAML.

**The dependency cache** is a job-level `cache:` list. Each entry is a preset name or a mapping with `paths` and `key_files`, both required:

```yaml
# crates/hod-pipeline/presets/cache/npm.yaml
paths: ['${npm_config_cache:-$HOME/.npm}']
key_files: ['**/package-lock.json', '**/npm-shrinkwrap.json']
```

```yaml
cache: [go, npm]
# expands to:
cache:
  - paths: ['${GOMODCACHE:-${GOPATH:-$HOME/go}/pkg/mod}', '${GOCACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/go-build}']
    key_files: ['**/go.sum']
    origin: hod/presets/cache/go@builtin
  - paths: ['${npm_config_cache:-$HOME/.npm}']
    key_files: ['**/package-lock.json', '**/npm-shrinkwrap.json']
    origin: hod/presets/cache/npm@builtin
```

- The built-in presets are `rust` (cargo's registry and git checkouts, not `target/`), `go`, `npm` and `pip`.
  - To cache compiled Rust dependencies, add a second entry for the profile directory (`paths: [target/debug]`, `key_files: ['**/Cargo.lock']`), set `CARGO_INCREMENTAL=0`, and delete the workspace's own crates at the end of the job's last step. An entry is saved only when its key changes, so it holds the third-party crates of one `Cargo.lock`. Hod's own pipeline does this (`.hod/trim-target.sh`).
- `paths` are expanded in the job's environment, with its `env:`, so `$HOME` and variables the image sets (`CARGO_HOME`, `GOPATH`) work, and `~/` means `$HOME/`. Only `${VAR}`, `${VAR:-default}` and `$VAR` are allowed: no quotes, backslashes, backticks or `$(`. A relative path is inside the workspace. A path must not be `/`, the workspace or one of its parents, and has no `..` segments.
- The entry's key is a hash of the files matched by `key_files`, the paths, the preset, the job's name and its image. Without an entry for that key, the newest entry of the same paths, job and image is restored, and a new entry is saved when the job succeeds. That is GitHub's `restore-keys` and GitLab's `fallback_keys`, without writing them by hand.
- It is restored just before the first step that runs: a job whose steps all hit the step cache restores nothing. It never skips work; the step cache does that (`cache.inputs` on a step).
- Restoring is best effort: a miss or a failed download only makes the job slower. Only the declared paths are restored.
- On the host executor only paths inside the workspace are cached; the host keeps its own caches.
- It shares the step cache's scopes and retention. Tag runs don't use it, and nor do jobs that hold a secret, an identity or `push:` ([runner-protocol.md](runner-protocol.md), section 8).
- `fresh: true` on a job turns off both caches for it, components' included: for a job whose output is released but that holds no credential itself (a build that a publishing job needs). The server gives it no cache scopes, and `hod local run` honours it too. With `cache:` on the job or on one of its steps, it is a compile error.

**`annotate: tsc`** (not built yet) applies regex patterns to the step's log as it streams, like GitHub's problem matchers:

```yaml
# components/presets/annotate/tsc.yaml
patterns:
  - regexp: '^(.+)\((\d+),(\d+)\): (error|warning) (TS\d+): (.+)$'
    file: 1
    line: 2
    column: 3
    severity: 4
    code: 5
    message: 6
```

- Matches become the same internal annotations that SARIF reports produce, so there is one display path.
- Regexes are fragile (multi-line errors, changed output formats, colour codes). Prefer `reports:` with SARIF when a tool supports it, and use an explicit parser component for tools with complex output.
- Patterns run on the runner with Rust's `regex` crate (linear time) and a per-pattern time limit.

### Everything that runs code is an explicit first-party component

Not built yet: components are KIL-96. Until then, steps call tools from their image, and log in with `secrets:` or `identity:` directly (section 16).

| GitHub action behaviour | Hod component |
|---|---|
| `setup-go`, `setup-node`, `setup-java`, ... | `hod/setup-go`, `hod/setup-node`, ... |
| `setup-node` `registry-url` / `.npmrc` | `hod/npm-auth` |
| `setup-java` `server-id` / `settings.xml` | `hod/maven-settings` |
| `setup-java` `gpg-private-key` | `hod/gpg-import` |
| `docker/login-action` | `hod/oci-login` |
| `docker/setup-qemu-action` + `setup-buildx-action` + `build-push-action` | `hod/build-image` (BuildKit, multi-arch, layer cache in Hod's cache store) |
| `aws-actions/configure-aws-credentials` and other clouds | `hod/aws-credentials`, `hod/gcp-credentials`, ... using Hod's OIDC token |

Safety comes from the component manifest, not from shorthands: a component declares the secrets and identity it needs and a `post:` cleanup. The compiler fails if the step isn't granted what the manifest asks for, and the core always runs `post:` at job end, even on failure.

```yaml
deploy:
  image: amazon/aws-cli:2.22.0
  steps:
    - uses: hod/aws-credentials@v1
      with: { role: arn:aws:iam::123456789012:role/deploy }
      identity: { audience: sts.amazonaws.com }   # granted to this step only
    - run: aws s3 sync dist/ s3://example-site/
```

## 8. Local runs share the server's code

`hod local run` (execute locally) and `hod plan` (dry run: which jobs would run for a given event, and why) use the same parser, compiler, CEL environment and runner code as the server.

**Rule:** no execution logic may exist only in the server. The shared run model (job decisions, workspaces, files, the step cache) is in [execution.md](execution.md).

Local-only concerns: events come from flags or local git state (`--event push --ref main`, `--event-file`), and secrets come from where `--secret NAME=env:VAR|file:PATH|cmd:COMMAND` says, or a prompt, never from production by default (section 16).

## 9. No GitHub Actions compatibility and no converter

Hod does **not** run GitHub actions and does not offer a GitHub Actions compatibility mode. There is also **no converter** (`hod import` or AI-assisted) from GitHub workflows to Hod pipelines. Teams port by hand; the format is deliberately familiar, so a typical repo takes under an hour (the v0.5 goal in VISION.md).

**Why:**
- Actions are opaque code, so they can't be cached safely under content-addressed caching.
- They assume GitHub's large runner VM, which conflicts with explicit images and reproducibility.
- Many call the GitHub API, which conflicts with being forge-neutral.
- Keeping up with GitHub's runtime protocols (cache, artifacts v4, OIDC, workflow commands) is a permanent maintenance cost. Gitea and Forgejo, which embed a fork of `act`, still only reach "familiar, not compatible."
- Every action is a supply-chain risk with access to the job's token.

**Why no converter:** converted pipelines would carry GitHub's assumptions (implicit runner, `setup-*` steps, untyped outputs) into Hod and miss caching, explicit images and setup components. A converter is also a second compatibility surface to maintain.

**Consequence:** the ecosystem advantage of the Actions marketplace has to be replaced by core primitives and first-party components (section 7) and the component system (section 10).

## 10. Hod components

Local step components are built (phase C1); published ones, template components and guards are not (C2, C3; KIL-96). The design is in [components.md](components.md), which takes precedence where this section is less precise. Components are Hod's reuse mechanism.

What runs today, a component in the repository:

```yaml
# .hod/components/install-squawk/component.yaml
name: install-squawk
runs: job                  # inside the job; `container` (the default) gives it one of its own
entrypoint: install.sh
shell: sh
requires: [curl, sha256sum]
outputs: {version: string}
exports: {path: true}      # it may add to PATH for the steps after it
```

```yaml
# .hod/pipeline.yaml
steps:
  - id: squawk
    uses: ./.hod/components/install-squawk
  - run: squawk --version   # on PATH now; steps.squawk.outputs.version holds its version
```

`hod component init <dir>` writes a skeleton, and `hod component test <dir>` runs the `examples:` in its `component.yaml`. [docs/examples/components/notify](../docs/examples/components/notify) is a `runs: container` component with a secret. They are called **components**, not "actions", to avoid confusion with GitHub and any expectation of compatibility. There are two kinds.

### Step components: an OCI image plus a typed manifest

```yaml
# component.yaml (published with the image)
name: slack-notify
inputs:
  channel: string             # no default, so required
  message: string
outputs:
  ts: { type: string }
needs:
  secrets: [SLACK_TOKEN]      # the step must be granted these
  network: [slack.com]        # egress allowlist
cache: never                  # side effects, so never skipped by the cache (the default)
```

Components that need an OIDC token declare `needs: { identity: { audience: ... } }`, and components that leave state behind declare a `post:` cleanup.

```yaml
# usage in a pipeline
steps:
  - id: notify
    uses: hod/slack-notify@v1    # resolved to a digest in hod.lock (C2); ./.hod/components/<name> for local ones
    with:
      channel: "#deploys"
      message: ${{ "Deployed " + vars.version }}
    secrets: [SLACK_TOKEN]
```

- Inputs and outputs are typed and checked when the pipeline compiles.
- Pure components (formatters, linters, generators) declare file inputs and outputs and set `cache: { by: [...] }`, so they get content-addressed caching.
- Components declare the secrets, network and identity they need, and the job must grant them. Nothing gets the job's whole token.
- Forge operations (create a release, comment on a PR) go through Hod's API, never a forge API directly, so components stay forge-neutral.
- Step components run in a container of their own (`runs: container`, the default) or inside the job (`runs: job`, for setup and auth). For macOS jobs (VM or host executor), a component can ship native binaries per OS and architecture in an OCI image index (not built: C2 publishes a single manifest, and the index comes when a component needs per-platform files).

### Template components: reusable jobs expanded at compile time

```yaml
jobs:
  service:
    uses: acme.internal/templates/go-service@v3
    with:
      go: go.mod
      deploy_to: '${{ vars.is_release ? "production" : "staging" }}'
      test: [ { run: go test ./... } ]     # a `steps` input
    needs: [lint]
    secrets: { deploy: PROD_DEPLOY }       # the template's name: the org's secret
```

Templates are a `component.yaml` with `jobs:` and typed inputs. They expand into the IR when the pipeline compiles, so `hod plan` and the UI show every job and nothing is hidden at runtime; every job they make records its origin. This is how platform teams give many repos one standard pipeline. The rules (names, which keys a caller may set, `inputs.*`, `steps` inputs, secrets) are in [components.md](components.md), section 9.

### Distribution and trust
- Both kinds are published as OCI artifacts to any registry. There is no hosted marketplace.
- Versions resolve to digests recorded in `hod.lock`.
- Signatures are verified with Sigstore; org policy limits which sources are allowed.
- Registries make mirroring and air-gapped installs straightforward.

### First-party components: `components/` in the Hod repo

Hod maintains popular components outside the core, in `components/` in the Hod repo (decided 2026-11-28):

- Each component and preset is versioned separately (for example tag `setup-go/v1.4.2`) and released independently of Hod, from Hod's own pipeline, signed with the Hod project key.
- Contents: setup components, registry and cloud auth, signing, image builds, notifications, releases, coverage upload, SBOM, plus the `cache` and `annotate` presets.
- It keeps ecosystem knowledge (Go, npm, Maven, ...) out of the core, so a fix to the npm preset ships without a Hod release.
- It proves the component format: if first-party components can be built with it, third parties can too, and they have real examples to copy.

### What the core provides to components

1. **Job environment interface:** a typed way to add to `PATH`, set env vars and write files that later steps see (GitHub uses `GITHUB_PATH` and `GITHUB_ENV`).
2. **Cache interface:** a component declares paths and key inputs; the core stores, restores and computes keys.
3. **Reports:** a component writes SARIF or JUnit; the core turns it into annotations and test results.
4. **Native execution:** on macOS and host executors, setup components must change the job's own environment, so they ship native binaries per OS and architecture and run in the job, not in a separate container.
5. **`post:` steps** that always run at job end, even on failure.
6. **Grant checks:** the compiler compares each step's `secrets:` and `identity:` grants with the manifest's `needs:`.

### Order of delivery
1. Core primitives and data presets (`cache:`, `annotate:`, `reports:`).
2. Components in three phases ([components.md](components.md), section 11): C1 the contract and local components; C2 publishing, `hod.lock`, trust, and the first-party setup and auth components; C3 template components and the egress guard.

**Prior art:** Drone and Woodpecker plugins (container images with settings as env vars), GitLab CI/CD components (typed templates), Tekton bundles (OCI distribution), CircleCI orbs (registry, and a reminder of the security risk).

## 11. Matrices

A job with `matrix:` runs once per combination of values. The compiler expands it into one job per **instance**, so `hod plan`, the UI and the server see every instance, and nothing is decided at run time.

```yaml
test:
  matrix:
    - os: [linux, macos]          # every combination of these
      go: ['1.22', '1.23']
    - os: windows                 # plus this one; a single value needs no list
      go: '1.23'
  fail_fast: true                 # a failed instance cancels the others
  max_parallel: 2                 # at most 2 instances at once
  runs-on: ['${{ matrix.os }}']
  image: golang:${{ matrix.go }}
  steps:
    - run: go test ./...
```

- **`matrix:` is a list of mappings** (GitLab's `parallel: matrix:`). Each mapping expands into every combination of its keys' values, the first key outermost, and the job's instances are the union, in order. One mapping can be written without the list. There is no `include`/`exclude` and no overriding of other job fields (open question 6, answered): an entry that differs is another entry of the list.
- **Values are strings, as written.** YAML scalars stay text, so `1.20` is `"1.20"`, never the number 1.2 (GitHub's version of this needs quotes).
- **Instances are named after their values** in their entry's key order, as GitHub does: `test (linux, 1.22)`. `HOD_JOB` is that name, and so is the status context (`hod/test (linux, 1.22) (push)`). Directories and container names use a safe form (`test.linux-1.22.<hash>`, `hod_pipeline::path_name`). Two combinations with the same values, or the same name, are compile errors.
- **`matrix.<key>` is a CEL `string`** anywhere in the job: `image`, `env`, `if`, steps' `env` and `if`. A key that only some entries set can't be read (a compile error naming the entry without it), so no instance meets a missing key at run time. Vars can't read `matrix`.
- **`runs-on` may use `${{ matrix.* }}`, and nothing else:** it is resolved when the pipeline compiles, since the server matches runners to the labels it stores when it plans the run.
- **`needs: [test]` waits for every instance**, gets all their files (execution.md, section 5), and `jobs.test.result` reads the matrix as one: `failure` if any instance failed (or errored), else `cancelled` if any was cancelled, else `skipped` if all were skipped, else `success`. Instances skipped by their `if:` don't skip the jobs that need the matrix. Needing a single instance isn't supported.
- **`fail_fast: true`** (default off: independent jobs keep going, section 1 of execution.md) cancels the matrix's other instances once one fails. **`max_parallel: N`** runs at most N of them at once; an instance waiting for its own concurrency group (section 12) doesn't count until the group admits it. Both work in `hod local run` and on the server, and are compile errors without `matrix:`.
- **Limits:** 256 instances per job (GitHub's and Tekton's), 512 jobs per pipeline after expansion.
- **Not yet:** matrices built from a job's output (GitHub's `fromJSON(needs.x.outputs.y)`; outputs are typed now, section 15, but this needs pipelines that grow at run time, open question 4; KIL-36), and `${{ matrix.* }}` in `files:` paths.

**Prior art:** GitHub's `strategy.matrix` (naming, `fail-fast`, `max-parallel`; its `include` merge rules are the part users get wrong most), GitLab's `parallel: matrix:` (the list of products, values as strings), Buildkite's `matrix` (adjustments add whole combinations), Tekton's `matrix` (the 256 limit).

## 12. Concurrency groups

A **concurrency group** runs its members one at a time. At the top of a pipeline, `concurrency:` makes each run a member; on a job, the job is one, across runs.

```yaml
concurrency:                      # one run per branch: a newer one cancels the older
  group: ci-${{ event.branch }}
  policy: cancel_other
jobs:
  deploy:
    concurrency: {group: deploy-prod}   # one deploy at a time, in order
    steps:
      - run: ./deploy.sh
```

- **`group`** is a template over `event` and `vars`, and a job's `matrix.*` (no `jobs.*`: it is chosen when the run is planned). An empty name fails the run's jobs (or the job) with reason code `expression`.
- **Groups are shared by the org's projects** (Buildkite's `concurrency_group`), so pipelines in two repositories can share a deploy target. The name is the group: pick names that say what they guard.
- **`policy`** says what a member does when it joins a busy group. The names are Temporal's schedule overlap policies, which schedules' `overlap:` uses too ([scheduling.md](scheduling.md), section 4):

| Policy | Behaviour | Like |
|---|---|---|
| `buffer_all` (default) | Wait behind every member that joined earlier | GitHub's `queue: max`, GitLab's `resource_group`, Buildkite |
| `buffer_one` | Wait, and supersede the members waiting before it | GitHub's default |
| `skip` | Don't run if the group is busy | Temporal's `skip` |
| `cancel_other` | Supersede every other member, running or waiting, then run once they have stopped | GitHub's `cancel-in-progress: true` |
| `allow` | No group: run in parallel. Top level only | |

- **Pull requests have a group by default:** without a top-level `concurrency:`, a pull request's runs share the group `pr:<project>:<number>` with `cancel_other`, so a new push supersedes the older runs (GitLab's auto-cancel of redundant pipelines; the projects in the CI-migration research write this by hand on GitHub). `concurrency: {policy: allow}` turns it off; any other top-level `concurrency:` replaces it.
- **The last started wins.** Members are ordered by when they joined: a run joins when it is created, a job when it is ready (its needs have ended and its `if:` is true). A rerun joins again, so with `cancel_other`, rerunning an older commit supersedes the newer run, as on GitHub.
- **Superseded members end `cancelled`**, with reason code `superseded` ("superseded by run #12", with the project when it is another's). Jobs that were running are stopped like any cancel, and end with that reason, not the runner's. A run whose job was superseded or skipped this way, and that has no failed job, ends `cancelled`, not `failure` (GitHub's run conclusion).
- **Members of one run queue among themselves**, whatever the policy: a run never supersedes itself. A job whose group is its run's own runs with the run.
- **A waiting member** shows `waiting` with what holds the group ("waiting for concurrency group prod (web run #12 holds it)"). A job in a group isn't retried on another runner once it has started (ARCHITECTURE.md, runners): it might still be running.
- **`hod local run`** runs one run, so the pipeline's group and the policies don't apply; jobs whose groups have the same name run one at a time, as on the server.
- **Not yet:** GitLab's `interruptible:` (jobs that superseding leaves alone), limits above one (Buildkite's `concurrency: N`), Buildkite's `eager` ordering, and resource pools ([scheduling.md](scheduling.md), section 4).

**Prior art (concurrency):** GitHub's `concurrency` (one pending run by default, `queue: max` since May 2026, `cancel-in-progress`; uv works around reruns cancelling the newest run with `run_attempt == 1 && ref || sha` in the group name), GitLab's `interruptible` with `workflow:auto_cancel` and `resource_group` with its `process_mode`s, Buildkite's cancel and skip intermediate builds and step `concurrency_group` (org-wide, `ordered` or `eager`), Temporal's overlap policies.

## 13. Failure handling

```yaml
jobs:
  test:
    timeout: 30m                  # the job's limit; 6h by default
    retry:                        # rules, in order: the first that matches and has attempts left
      - {exit_codes: [137], max: 2}
      - {when: [timeout, error]}
    steps:
      - run: ./flaky-integration-tests
        timeout: 10m
  lint:
    allow_failure: true           # reported, but doesn't fail the run
    steps:
      - run: cargo clippy
      - run: ./check-links
        allow_failure: {exit_codes: [2]}
```

- **`timeout:`** is a duration (`90s`, `30m`, `1h30m`, `2d`) on a job or a step. When it runs out, the running step gets SIGTERM, then SIGKILL after 10 s (the server's cancel grace), with everything it started: a host step runs in a process group of its own, and a container step's group is killed inside the container. A step that runs out of time ends `timed_out` and fails its job; a job that does ends `timed_out`. Both have reason code `timeout`, and read as `failure` in CEL.
- **Default and cap.** A job without `timeout:` gets 6 h (GitHub's default), the server's `HOD_JOB_TIMEOUT`; `HOD_MAX_JOB_TIMEOUT` caps every job (no cap by default). Runners enforce the limit; the server's lease watcher stops a job a runner lets run past it by the grace and two lease renewals.
- **`retry:`** runs a job that didn't succeed again, as a new attempt on any runner (Buildkite's `retry.automatic`). It is a list of rules `{when, exit_codes, max}`:
  - `when` is one or more of `failure` (the pipeline's: a step failed), `timeout`, `error` (setup, storage, checkout, the runner) and `oom` (a step failed after the kernel killed a process of the job for lack of memory, reason `oom`; `failure` matches it too); a rule without `when` or `exit_codes` matches all of them; a job that ends with `config` (an image that doesn't exist, say) or `bad_output` is never retried;
  - `exit_codes` matches failures of a step with one of those codes (so `when` must include `failure` or `oom`, if given);
  - `max` is how many more attempts the rule allows: 2 by default, at most 10, counted per run attempt;
  - the first rule that matches and has attempts left runs the job again; `retry: 3` is short for `[{max: 3}]`.

  Cancelled and superseded jobs are never retried. A job the server's lease watcher stops for running out of time counts as a timeout. A runner that disappears keeps its own free retries (server-state.md, section 3); once they are used up, `when: error` rules apply (not to a job runners kept taking without starting), except to a job in a concurrency group that had started (it might still be running). A job no runner took (`no_runner`) is never retried: no runner would take it now either. `fail_fast` waits for a failure that is final.
- **`allow_failure:`** is `true` (every failure, timeout and error, including a lost runner and no runner taking the job) or `{exit_codes: [...]}` (failures of a step with one of those codes). On a step, its failure doesn't fail the job: later steps run. On a job, the job keeps its real result, marked allowed (`failure (allowed)` in the CLI, `allowed: true` in the API, a success commit status "failed, allowed: …"), and reads as a success everywhere else: the jobs that need it run, `jobs.<name>.result` is `"success"`, a matrix's result and `fail_fast` ignore it, and the run can succeed (GitHub's `continue-on-error`). Retries come first: only a failure no rule retries is allowed.
- **`hod local run`** does the same: timeouts, `allow_failure:`, and `retry:` within the run, with each attempt's logs in `logs/<job>/attempt-N/`.
- **Not yet:** `post:` cleanup steps that run on failure, timeout and cancel; a run-level timeout; `retry.manual` (who may rerun, such as no reruns of a deploy); GitLab's `allow_failure` warnings in the UI.

**Prior art (failure handling):** GitHub's `timeout-minutes` (jobs and steps, 360 by default) and `continue-on-error` (an allowed failure reads as success), GitLab's `timeout`, `retry: {max, when, exit_codes}` and `allow_failure: {exit_codes}`, Buildkite's `timeout_in_minutes`, `retry.automatic` rules (`exit_status`, `limit` up to 10) and `soft_fail`, Tekton's `timeout`, `retries` and `onError: continue`.

## 14. Service containers

A job's `services:` are containers that run beside it for as long as it runs, such as a database for its tests. They start, and are ready, before the first step, and are removed with the job.

```yaml
test:
  image: rust:1.91
  matrix: {pg: ['16', '17']}
  services:
    postgres:
      image: postgres:${{ matrix.pg }}
      env: {POSTGRES_PASSWORD: hod}
      command: [-c, fsync=off]          # arguments; replaces the image's CMD
    redis: redis:7                      # short for {image: redis:7}
  steps:
    - run: cargo test                   # postgres://postgres:hod@localhost:5432
```

- **A map from names to services.** A name is a DNS label (lowercase letters, digits and `-`, up to 63 characters) and can't be `localhost`. `name: image` is short for `{image: …}`.
- **Fields:** `image` (required), `env`, `command` and `entrypoint` (lists of arguments; as in Docker, a new `entrypoint` drops the image's CMD), `ports`, and `ready`. Every string is a template in the job's scope, so `${{ matrix.* }}` picks a version. There are no raw `docker run` options.
- **Steps reach a service at `localhost:<port>` and at `<name>:<port>`.** The job and its services share one network namespace, like the containers of a Kubernetes pod ([ADR-0016](adr/0016-services-share-the-jobs-network.md)). The cost: two services of a job can't listen on the same port; give one another port with `command:`.
- **Ready before the first step.** A service is ready when its `ready:` script exits 0 (`ready: pg_isready -h 127.0.0.1`, run in the service with `sh -c`); else, when its image has a HEALTHCHECK, once that says healthy; else once its `ports:`, or the ports its image EXPOSEs, are listening. A service with none of these isn't waited for. It has 60 s, or `ready: {run: …, timeout: 2m}` (a `ready:` with only `timeout` keeps the other checks). A service that isn't ready in time, or exits first, fails the job with reason code `setup`, and its last 20 lines are in the setup log.
  - Postgres's image starts a temporary server on its Unix socket only while it initialises, so the ports check is right for it, and a `pg_isready` without `-h 127.0.0.1` can pass too early.
- **Logs.** Each service's output is a log of its own, kept like the job's (rest-api.md, section 5; `hod logs --service <name>`). `hod local run` writes it to `logs/<job>/service-<name>.log` and prints a failed job's services' last lines (`--service-logs` prints all of it as it comes). A service that stops while the job runs is noted in the step's log; the job goes on, and the step that needed it fails on its own.
- **Where they run:** container jobs only (a host job with services fails with `config`, as on GitHub). With `docker: true`, they share the namespace with the job's Docker daemon. They need no runner capability: they aren't privileged.
- **Not yet:** services for a single step, Compose files, a workspace mount for init scripts, per-service memory and CPU limits, and private images' credentials (`registries:`, not in v0 yet).

**Prior art (services):** GitHub's `services` (the label as hostname in container jobs but `localhost` on the runner, which is its most-asked question; a wait only if the image has a health check), GitLab's `services` (aliases, a port wait, service logs behind `CI_DEBUG_SERVICES`), CircleCI's secondary images and Tekton's sidecars (one namespace, `localhost`), Bitbucket's per-service memory, Dagger's service bindings. Research: [design/research/services.md](research/services.md).

## 15. Outputs

A step's `outputs:` declares typed values it writes, one file each, to `$HOD_OUTPUTS/<name>`. The jobs that need its job read them as `jobs.<job>.outputs.<name>`. Files between jobs are `files:` (execution.md, section 5).

```yaml
jobs:
  plan:
    steps:
      - run: |
          ./scripts/version.sh > "$HOD_OUTPUTS/version"
          echo true > "$HOD_OUTPUTS/publish"
          echo '["linux", "macos"]' > "$HOD_OUTPUTS/targets"
        outputs: {version: string, publish: bool, targets: list(string)}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish
    env:
      VERSION: '${{ jobs.plan.outputs.version }}'
    steps:
      - run: ./release.sh "$VERSION"
```

- **Declared on the step, with a type**, so a step cache hit knows which values to restore. Names are CEL identifiers (`[A-Za-z_][A-Za-z0-9_]*`, not a reserved word) and unique in the job; there is no job-level map to repeat them in (GitHub writes them twice).
- **Four types:** `string` (the file's text, without trailing newlines, so `echo` works; inner newlines stay), `bool` (`true` or `false`), `int` (a decimal 64-bit integer) and `list(string)` (a JSON array of strings). Whitespace around a `bool`, `int` or list is ignored. Maps and lists of other types come with matrices built from outputs (KIL-36).
- **Written as files, one per value.** No `name=value` lines and delimiters as with `$GITHUB_OUTPUT`, so multi-line strings just work and nothing can be injected. `$HOD_OUTPUTS` is outside the workspace (`/hod/outputs` in containers), so values never show up in `git status`, `files:` or `cache.inputs`; it lasts the whole job, so a later step can read an earlier one's file.
- **Checked when the step ends.** A declared output the step didn't write fails the job with `missing_output`, as a missing file does. An output that is a link out of `$HOD_OUTPUTS` fails it with `bad_output` (execution.md, section 5). A value that isn't of its type, over 16 KiB, or outputs over 64 KiB per job fail it with `bad_output`, naming the output and the rule; the message points to `files:` for anything large. `retry:` and `allow_failure:` don't apply: the step would write the same again.
- **Read by the jobs that directly need the producer**, like its files and `jobs.<job>.result`: in the job's `if:`, `image:` and `env:`, its services, and its steps' `if:` and `env:`. Not in `runs-on` or `concurrency.group` (chosen when the run is planned), and not in vars. A job name with `-` reads as `jobs["build-linux"].outputs.x`.
- **Type-checked when the pipeline compiles.** `if: jobs.plan.outputs.version` is an error ("must be bool, but … is string"), and so is a typo, with a hint: `job plan has no output "publsh" (did you mean "jobs.plan.outputs.publish"?); it has version, publish, targets`. Reading the outputs of a job not in `needs` says to add it.
- **Only a succeeded job has outputs.** A job that reads outputs and nothing else of a need is skipped when the need didn't succeed (`dependency`), as any job is. One whose `if:` also reads the need's `result` decides for itself, and reading an output of a need that failed or was skipped is then an evaluation error, which fails it with `expression`, unless guarded: `jobs.plan.result == "success" && jobs.plan.outputs.publish`. GitHub reads an empty string instead, which hides the mistake. A job allowed to fail (`allow_failure:`) reads as a success but has no outputs.
- **Matrices:** the instances must agree, as with files. Each value read is the one every succeeded instance wrote; two different values fail the reading job with `output_conflict`, naming the instances. Per-instance values wait for needing a single instance (KIL-38).
- **Where they show up:** `hod local run` prints each job's outputs in its summary, and `--files <dir>` writes `<dir>/<job>.outputs.json`. The REST API's run and job endpoints list them (rest-api.md), and `hod view` prints them under the jobs. On the server they are rows of `job_output_values` (server-state.md); an assignment carries only the outputs its job reads.
- **Later steps of the same job read them as `steps.<id>.outputs.<name>`** once the step has an `id:`, in their `if:` and `env:`, along with `steps.<id>.result` (`success`, `failure`, `skipped` or `cancelled`, before `allow_failure:` applies, like GitHub's `outcome`). Only the steps before them, so a typo or a later step's id is a compile error with a hint. A step's `if:` and env are evaluated when the step is reached, since they may read the steps before it; on the server, a step whose `if:` reads them still gets its secrets, and the job process decides. A step that didn't succeed has no outputs.

  ```yaml
  steps:
    - id: scan
      run: ./scan.sh   # writes $HOD_OUTPUTS/found
      outputs: {found: bool}
    - run: ./report.sh
      if: steps.scan.outputs.found
  ```
- **Not yet:** a `default:` per output, matrices built from outputs (KIL-36), per-instance outputs (KIL-38).
- **A value that contains a granted secret fails the step** (`bad_output`) instead of being silently dropped, as GitHub does (section 16).

**Prior art (outputs):** GitHub's `$GITHUB_OUTPUT` and job `outputs:` (untyped strings, declared twice, empty when the producer was skipped, silently dropped when they contain a secret, 1 MB per job), GitLab's dotenv reports (`artifacts:reports:dotenv`, 5 KB per file), Tekton's `results` (one file per value at `$(results.x.path)`, typed `string`, `array`, `object`, 4 KB by default), Argo's `outputs.parameters` (with `default`), Buildkite's `meta-data` (100 KB, over 1 KB discouraged). Research: [design/research/job-values.md](research/job-values.md).

## 16. Secrets

A job or a step names the secrets it is granted; the full design, with what it protects against and the phases still to come, is [secrets.md](secrets.md).

```yaml
jobs:
  publish:
    secrets: [NPM_TOKEN]                          # every step of the job
    steps:
      - run: npm publish --ignore-scripts
  deploy:
    steps:
      - run: ./scripts/fetch-config               # no secrets
      - run: ./scripts/deploy
        secrets:
          - DEPLOY_KEY                            # $HOD_SECRETS/DEPLOY_KEY
          - { name: SLACK, env: SLACK_TOKEN }     # also in $SLACK_TOKEN
```

- **A grant is a name, or `{ name, env }`** to also put the value in a variable. Names are variable names and match exactly. A step's own grant of a name the job grants too wins, so it can add a variable.
- **Files first.** Each granted secret is a file in `$HOD_SECRETS` (a tmpfs at `/run/hod/secrets` in containers), mode 0400, written just before the step and removed when it ends. Steps that aren't granted a secret don't see it.
- **No values in expressions.** There is no `secrets` variable in CEL: a value can't reach `env:`, `if:`, names or outputs, and is never in the IR.
- **A step with secrets is never cached;** `cache:` on it is an error, as for `push:`.
- **Errors when the pipeline compiles:** an empty list, a bad name, a name granted twice, a built-in variable as `env`, two secrets mapped to one variable, and a variable also set in `env:`.
- **Masked:** every value a job is granted is replaced by `***` in all of its output, line by line. Masking catches accidents, not attackers: a step that has a secret can send it anywhere.
- **The job is the boundary, not the step.** Steps share a container, so a process an earlier step left behind can read a later step's secrets. Put the step that uses a high-value secret in a job of its own, which gets only the `files:` it needs: [docs/examples/hod-pipeline-secrets.yaml](../docs/examples/hod-pipeline-secrets.yaml) builds and tests in one job and publishes in the next. A host job (`runs-on: [macos]` or `[windows]` without an image) that has secrets runs alone on its runner, since host jobs share the runner's OS user.
- **`hod local run`** asks for each granted secret: `--secret NAME=env:VAR`, `NAME=file:PATH` or `NAME=cmd:COMMAND`, else a prompt on a terminal, else an error before anything runs. It reads nothing it wasn't told to.
- **On the server,** secrets are stored with `hod secret set`, for a project or org-wide (the project's wins), with an optional CEL rule over the run's event such as `event.is_default_branch`. A job gets them when it is assigned. A granted secret that isn't set, whose rule doesn't hold, or any secret on a fork's run fails the job with `secret` before it starts, naming the secret and the step; a step whose `if:` is already false needs nothing.
- **OIDC identity:** `identity: {audience: sts.amazonaws.com}` on a step (or a job), or a list of `{name, audience}`, gives the step short-lived tokens signed by its org's issuer, for clouds and Vault to trust instead of a stored key. Each is a file in `/run/hod/identity/<name>` (`token` by default, `$HOD_IDENTITY_TOKEN_FILE` for the first), refreshed while the step runs, masked, never cached. Fork runs get none; `hod local run` needs `--identity NAME=cmd:COMMAND` or `file:PATH` for each grant ([secrets.md](secrets.md), phase S6; [ADR-0019](adr/0019-oidc-issuer.md)).
- **Not yet:** component `needs: { secrets }` and `needs: { identity }` checks ([secrets.md](secrets.md), section 2).

**Prior art (secrets):** GitHub's `${{ secrets.X }}` (any step can read any secret in an expression, an empty string when missing), GitLab's file variables, BuildKit's `RUN --mount=type=secret,id=X,env=Y`, Buildkite's pipeline `secrets:`, Dagger's `env://`, `file://` and `cmd://` providers, act's `-s NAME`. Research: [design/research/secrets.md](research/secrets.md).

---

## 17. Job groups

Built 2026-12-03, decided 2026-12-02 ([ADR-0022](adr/0022-job-groups.md)); the full design, prior art and the numbers from real pipelines are in [job-groups.md](job-groups.md).

```yaml
jobs:
  test:
    from: ./.hod/jobs/test.yaml      # or a list of files
    if: changed("src/**")
  release:
    from: ./.hod/jobs/release.yaml
    needs: [test]
```

- `pipeline.yaml` keeps the wiring (`on:`, and `needs:` and `if:` between groups); a group file has one key, `jobs:`, and holds the work.
- Group files live under `.hod/jobs/`, and a file may be used by several groups. The group entry sets only `from`, `needs`, `if` and `matrix`, which apply to every job in it. Jobs are named `<group>/<job>` (`test/unit`); inside a group file, siblings are named by their short names, in `needs:` and in expressions.
- A group takes no inputs: it's part of the same pipeline and reads `event`, `vars` and the outputs of what it needs. Anything with arguments is a component (section 10).

---

## Open questions

1. **Forge-neutral event schema.** One normalized `event` type for GitHub, GitLab, Gitea and Bitbucket. It becomes the CEL type definitions, so it's a public API. A v0 covering push, pull request, tag, manual and schedule events is in [`proto/hod/v1/event.proto`](../proto/hod/v1/event.proto). It is checked against Forgejo's and GitLab's real payloads (recorded in `crates/hod-forge/tests/fixtures/forgejo/` and `…/gitlab/`, [forges.md](forges.md)) and GitHub's examples; Bitbucket's are still to check. `changed_files` come from git on the server, not from payloads. Manual runs (`hod run trigger`) are always allowed for now, without an `on:` entry; `on.manual` with inputs comes with [scheduling.md](scheduling.md). Scheduled runs are always allowed too: schedules live on the server, and `event.name` is the schedule's name ([ADR-0017](adr/0017-schedules-live-on-the-server.md)).
2. **Cache correctness.** How to detect undeclared inputs (wrong cache hits) and handle network access. Fork PRs can't poison shared caches: the server picks each run's cache scopes ([runner-protocol.md](runner-protocol.md), section 8).
3. **PR trust model.** Which config a fork PR runs (its own or the base branch's), and what it can access.
4. **Pipelines that grow at runtime.** Jobs that emit more IR (monorepos, test splitting). In v0 or later?
5. **Policy language.** OPA, Cedar, or CEL. CEL would mean one language for conditions and policies.
6. ~~**Matrix overrides.**~~ Answered (2026-11-24): no overrides and no `include`; a matrix is a list of entries (section 11).
7. **Job environment interface.** The exact typed format components use to export `PATH`, env vars and files to later steps.
8. **Component startup cost.** Pulling an image for a short step is slow. How aggressively should runners cache component images?
9. **Still to design:** cross-repo triggers (concurrency groups are in section 12, timeouts and retries in section 13; schedules, manual inputs and resource pools in [scheduling.md](scheduling.md)), cleanup steps (`post:`), environments and approvals, test-result parsing, resource requests. Typed outputs are in section 15.
