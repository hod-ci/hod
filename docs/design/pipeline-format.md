# Pipeline Format

**Status:** accepted for v0 · **Started:** 2026-11-18 · **Decisions:** [ADR-0001](../adr/0001-protobuf-ir.md) to [ADR-0006](../adr/0006-components.md)

The design of Kiln's pipeline format. Each section says what we chose, why, and what we rejected. This doc keeps evolving; the ADRs record each decision as it was made. Worked examples live in [`docs/examples/`](../examples/):

| File | What it shows |
|---|---|
| `kiln-pipeline.yaml` / `github-ci.yml` | A typical Go service (test, lint, build, deploy) in Kiln and in GitHub Actions |
| `kiln-pipeline-advanced.yaml` / `github-ci-advanced.yml` | Cross-platform CLI, npm and Maven publishing, multi-arch image |

---

## Summary

1. **YAML in a GitHub-like shape**, with strict validation.
2. **CEL is the expression language.** Expressions are type-checked when the pipeline compiles.
3. **Expression values reach scripts only through env vars**, never pasted into `run:` text.
4. **Every job's environment is explicit** (`image:`), never a hidden giant runner.
5. **`runs-on` picks where; runner pools decide how.** The executor is not a pipeline concern.
6. **Checkout is automatic and toolchains come from images or `tools:`.** No setup steps.
7. **What GitHub's `setup-*` actions do is built in:** caching, annotations, registries, signing, identity, image builds.
8. **Local runs share the server's code.** No execution logic lives only in the server.
9. **No GitHub Actions compatibility and no converter.** Kiln does not run GitHub actions or import GitHub workflows.
10. **Kiln components are the reuse mechanism:** typed step components (OCI images) and template components (expanded at compile time).

---

## 1. YAML in a GitHub-like shape

Pipelines are YAML at `.kiln/pipeline.yaml`, with a top-level `version:`. The keys follow GitHub Actions where the meaning is the same (`on`, `jobs`, `steps`, `needs`, `runs-on`, `matrix`, `services`, `env`, `environment`) so people moving from GitHub feel at home.

- **Strict schema.** Unknown keys are errors, not silently ignored. A typo like `default:` for `defaults:` fails validation instead of doing nothing.
- **Errors point at file, line and column.**

**Why:** familiarity lowers the cost of switching. The common complaints about GitHub Actions are about the expression language, silent misconfiguration and untestable logic, not about YAML's shape (see [Dan Manges, "Solving the Pain that is CI/CD"](https://www.dan-manges.com/blog/solving-the-pain-that-is-ci-cd) and [WarpBuild, "GitHub Actions challenges"](https://warpbuild.com/blog/github-actions-challenges)).

## 2. CEL is the expression language

Conditions and computed values use [CEL](https://github.com/google/cel-go) (`cel-go`), with the `strings` and `bindings` extensions enabled.

- `if:` and `vars:` are always CEL and need no wrapper. Other fields use `${{ ... }}`.
- `vars:` holds named expressions that can be reused anywhere (`vars.is_release`).
- Contexts (`event`, `jobs`, `matrix`, `vars`) are declared as protobuf types, so expressions are **type-checked when the pipeline compiles**, not when a job runs. A typo like `event.pul_request` fails before anything starts.
- Checked expressions are stored in the IR as `CheckedExpr` protos.
- Evaluation has a cost limit, so untrusted PR configs can be evaluated safely on the server.

**Why CEL:**
- The IR is protobuf, and CEL type-checks against proto messages natively.
- It has a spec and conformance tests, so the TypeScript SDK and the UI can evaluate expressions the same way the Go server does (for example, previewing whether a job would run).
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

- When a job has no `image:`, it runs in its runner pool's **default image**: small (git, curl, a shell), versioned, and not an everything-image.
- The **resolved image digest** is shown for every run in the UI and in `kiln plan`.
- An org policy, `require_image: true`, makes `image:` mandatory for teams that want strict reproducibility.

**Why:** an image pinned by digest is byte-for-byte the same in CI and on a laptop. This is the thing `act` can never offer for GitHub workflows, because GitHub's runner image is huge, changes weekly and has no versioned contract.

## 5. `runs-on` picks where; runner pools decide how

Pipelines select runners with `runs-on` labels, as in GitHub. They never name an executor.

Runner pools are declared once in the org config repo, and each pool declares its executor:

```yaml
pools:
  linux:     { labels: [linux, amd64],     executor: container, default_image: kiln/base:1 }
  windows:   { labels: [windows, amd64],   executor: container }   # Windows containers
  mac:       { labels: [macos, arm64],     executor: vm }          # macOS VMs via Tart
  mac-minis: { labels: [macos, bare],      executor: host }        # fallback: no image, tools: only
  untrusted: { labels: [linux, untrusted], executor: microvm }
```

| Executor | Runs | `image:` |
|---|---|---|
| `container` | Linux or Windows containers | required or pool default |
| `kubernetes` | one pod per job | required or pool default |
| `microvm` | Firecracker VM (untrusted builds) | required or pool default |
| `vm` | macOS VMs (Tart) | macOS VM image |
| `host` | directly on the machine, per-job sandboxed tool prefix | not allowed; use `tools:` |

The control plane:
1. Matches `runs-on` labels to a pool.
2. Checks at compile time that the image's OS and type match the pool. For example, a Linux image on the `mac` pool fails before the run starts:
   `job cli (os=macos): image golang:1.23 is linux/arm64, pool "mac" runs macOS VM images`
3. Without `image:`, uses the pool's default image if it has one, or runs directly on host pools.
4. Routes fork PRs to the untrusted pool regardless of what the YAML says.

The `host` executor is a fallback for teams with plain Mac or Windows machines who don't want to manage images. It gives up the reproducibility of section 4, so the UI marks host-executor runs.

`kiln run` maps `runs-on` to the local machine: on a Mac, `macos` jobs run directly and Linux jobs run in Docker.

**Why:** platform teams can change infrastructure (Docker to Firecracker, new Mac hosts) without touching any pipeline, and security routing is enforced centrally.

## 6. Automatic checkout, no setup steps

**Checkout is automatic.** The source at the run's commit is an input of every job. Options and opt-out:

```yaml
checkout: false                              # jobs that don't need code
checkout: { depth: 0, submodules: true, lfs: true }
```

**Toolchains come from the image or from `tools:`.** There is no `setup-go`/`setup-node` equivalent.

```yaml
tools:
  go: go.mod        # a file path means "read the version from this file"
  node: .nvmrc
  terraform: 1.9    # or a literal version
```

- `tools:` installs toolchains (using mise underneath), cached by tool, version, OS and architecture.
- On host executors, tools install into a per-job sandboxed prefix, not globally.
- If the image already provides a tool, the image wins and `tools:` only installs what's missing.
- **`tools:` is early-roadmap, not "later".** macOS and Windows jobs and teams migrating from GitHub need it.

## 7. What `setup-*` actions do is built in

GitHub's setup actions do much more than install a binary. Kiln covers the useful parts as first-class features:

| GitHub action behaviour | Kiln feature |
|---|---|
| Dependency caching (`setup-node` `cache:`, `setup-ruby` `bundler-cache`) | `cache: [go, npm, maven, bundler, ...]` presets that know each tool's folders and lockfiles |
| Problem matchers (inline annotations) | `annotate: go` / `[eslint, tsc]` / `maven`, shown in Kiln's UI and on the forge PR |
| `setup-node` `registry-url` / `.npmrc`, `setup-java` `settings.xml` | Pipeline- or org-level `registries:`, opted into per job, auth through OIDC where supported |
| `setup-java` `gpg-private-key` | `signing: { gpg: SECRET_NAME }`, job-scoped keyring wiped when the job ends |
| `docker/setup-qemu-action` + `setup-buildx-action` + `build-push-action` | Native `build:` step: BuildKit with multi-arch and layer caching in Kiln's cache store |
| `aws-actions/configure-aws-credentials` etc. | `identity:` using Kiln's OIDC tokens |
| Docker available on the VM | `docker: true` gives the job its own Docker daemon (for Testcontainers and similar) |

Content-addressed step caching (`cache.inputs`, `outputs:`) is defined in [ARCHITECTURE.md](../../ARCHITECTURE.md#caching).

## 8. Local runs share the server's code

`kiln run` (execute locally) and `kiln plan` (dry run: which jobs would run for a given event, and why) use the same parser, compiler, CEL environment and runner code as the server.

**Rule:** no execution logic may exist only in the server.

Local-only concerns: events come from flags or local git state (`--event push --ref main`, `--event-file`), and secrets come from a file or a prompt, never from production by default.

## 9. No GitHub Actions compatibility and no converter

Kiln does **not** run GitHub actions and does not offer a GitHub Actions compatibility mode. There is also **no converter** (`kiln import` or AI-assisted) from GitHub workflows to Kiln pipelines. Teams port by hand; the format is deliberately familiar, so a typical repo takes under an hour (the v0.5 goal in VISION.md).

**Why:**
- Actions are opaque code, so they can't be cached safely under content-addressed caching.
- They assume GitHub's large runner VM, which conflicts with explicit images and reproducibility.
- Many call the GitHub API, which conflicts with being forge-neutral.
- Keeping up with GitHub's runtime protocols (cache, artifacts v4, OIDC, workflow commands) is a permanent maintenance cost. Gitea and Forgejo, which embed a fork of `act`, still only reach "familiar, not compatible."
- Every action is a supply-chain risk with access to the job's token.

**Why no converter:** converted pipelines would carry GitHub's assumptions (implicit runner, `setup-*` steps, untyped outputs) into Kiln and miss caching, explicit images and `tools:`. A converter is also a second compatibility surface to maintain.

**Consequence:** the ecosystem advantage of the Actions marketplace has to be replaced by Kiln's built-in features (section 7) and Kiln components (section 10).

## 10. Kiln components

Components are Kiln's reuse mechanism. They are called **components**, not "actions", to avoid confusion with GitHub and any expectation of compatibility. There are two kinds.

### Step components: an OCI image plus a typed manifest

```yaml
# component.yaml (published with the image)
name: slack-notify
inputs:
  channel: { type: string, required: true }
  message: { type: string, required: true }
outputs:
  ts: { type: string }
needs:
  secrets: [SLACK_TOKEN]      # the job must grant these
  network: [slack.com]        # egress allowlist
cache: false                  # side effects, so never skipped by the cache
```

```yaml
# usage in a pipeline
steps:
  - id: notify
    uses: components.kiln.dev/slack-notify@v1    # resolved to a digest in kiln.lock
    with:
      channel: "#deploys"
      message: ${{ "Deployed " + vars.version }}
    secrets: [SLACK_TOKEN]
```

- Inputs and outputs are typed and checked when the pipeline compiles.
- Pure components (formatters, linters, generators) declare file inputs and outputs and set `cache: true`, so they get content-addressed caching.
- Components declare the secrets, network and identity they need, and the job must grant them. Nothing gets the job's whole token.
- Forge operations (create a release, comment on a PR) go through Kiln's API, never a forge API directly, so components stay forge-neutral.
- Step components run as Linux or Windows containers. For macOS jobs (VM or host executor), a component can ship native binaries per OS and architecture in an OCI image index.

### Template components: reusable jobs expanded at compile time

```yaml
jobs:
  service:
    uses: acme.internal/templates/go-service@v3
    with:
      go: go.mod
      deploy_to: ${{ vars.is_release ? "production" : "staging" }}
```

Templates are YAML with typed inputs (like GitLab CI/CD components). They expand into the IR when the pipeline compiles, so `kiln plan` and the UI show every job and nothing is hidden at runtime. This is how platform teams give many repos one standard pipeline.

### Distribution and trust
- Both kinds are published as OCI artifacts to any registry. There is no hosted marketplace.
- Versions resolve to digests recorded in `kiln.lock`.
- Signatures are verified with Sigstore; org policy limits which sources are allowed.
- Registries make mirroring and air-gapped installs straightforward.

### Order of delivery
1. Built-ins (section 7) for what nearly every pipeline needs.
2. Template components, because they're cheap (compile-time expansion only) and platform teams need them.
3. Step components, starting with 20–30 first-party ones (notifications, releases, coverage upload, SBOM) to prove the manifest format before third parties depend on it.

**Prior art:** Drone and Woodpecker plugins (container images with settings as env vars), GitLab CI/CD components (typed templates), Tekton bundles (OCI distribution), CircleCI orbs (registry, and a reminder of the security risk).

---

## Open questions

1. **Forge-neutral event schema.** One normalized `event` type for GitHub, GitLab, Gitea and Bitbucket. It becomes the CEL type definitions, so it's a public API.
2. **Cache correctness.** How to detect undeclared inputs (wrong cache hits), handle network access, and prevent fork PRs from poisoning shared caches.
3. **PR trust model.** Which config a fork PR runs (its own or the base branch's), and what it can access.
4. **Pipelines that grow at runtime.** Jobs that emit more IR (monorepos, test splitting). In v0 or later?
5. **Policy language.** OPA, Cedar, or CEL. CEL would mean one language for conditions and policies.
6. **Matrix overrides.** Should matrix entries be able to override job fields directly (`matrix.include`)?
7. **Component startup cost.** Pulling an image for a short step is slow. How aggressively should runners cache component images?
8. **Still to design:** triggers (cron, manual with typed inputs, cross-repo), concurrency and deploy locks, failure handling (timeouts, retries, cleanup steps), environments and approvals, test-result parsing, resource requests, typed step and job outputs.
