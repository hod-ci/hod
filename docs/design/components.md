# Components (milestone 3): design and phases

Tracks the components work for milestone 3 (ARCHITECTURE.md, Milestones; KIL-96). Components are how Kiln reuses steps and jobs, in place of GitHub actions (ADR-0004). Kiln's first-party setup and auth logic ships as components too (ADR-0005, ADR-0006). Planned 2026-11-27 from the research in [docs/research/components.md](../research/components.md): prior art, StepSecurity harden-runner read from source, and the 2025–2026 incidents. Nothing here is built yet.

Decided with the user on 2026-11-27:
- **Three phases.**
  - **C1:** the contract and local components.
  - **C2:** publishing, `kiln.lock`, trust and the first-party set.
  - **C3:** templates and the egress guard.
- **Two run modes, declared in the manifest:**
  - `runs: container`, the default: the component gets a container of its own, with the job's workspace mounted;
  - `runs: job`: it runs inside the job's container, for setup and auth components that change the job.

  WASM is a spike later.
- **Sources:**
  - local paths (`./.kiln/components/<name>`);
  - OCI registries, pinned by digest.

  No git.
- **Inputs arrive three ways:** as env vars, as one file per input, and as one JSON document. They're never pasted into script text.
- **Exports are declared** in the manifest and checked when the pipeline compiles. Only components export.
- **Credentials an auth component writes** exist only during the steps granted the secret they hold.
- **The seal:**
  - a `uses:` step never takes `run:` or `image:`;
  - `env:` and `dir:` are allowed, except on steps whose secrets are released because of which component they run.
- **No nesting:** a step component can't use other step components. Templates compose.
- **Trust (C2):**
  - Sigstore signatures, keyless from known issuers or with org keys;
  - a 3-day cooldown for third-party versions;
  - tag-move alarms;
  - policy in the server's TOML, seeded into Postgres per org;
  - runners fetch component files from the server.

Each phase ends with something that runs. After every phase, `just test` (with `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB` on) and `kiln run --network host` on Kiln's own pipeline must pass.

## 1. What this protects, and what it doesn't

**Protects against:**
- **Injection through inputs.** Inputs reach code as env vars and files, never as script text (GitHub's `${{ inputs.x }}` in `run:`, GitLab's `$[[ ]]`).
- **A tag repointed upstream** (tj-actions in 2025; trivy-action in 2026, where 75 of its 76 tags were force-pushed). Pipelines use digests from `kiln.lock`, so a moved tag changes nothing. `kiln components update` reports the move as a probable compromise instead of taking it (C2).
- **A malicious new version** that looks like a normal release. A 3-day cooldown holds third-party versions back, and the update diff calls out new secrets, new hosts and a switch to `runs: job` (C2).
- **Earlier steps reading a component's secret.** A `runs: container` component runs in its own container and PID namespace. Processes left behind by earlier steps can't read its environment or memory.
- **Install scripts stealing registry credentials.** The `.npmrc` that `npm-auth` writes is only there during the steps granted `NPM_TOKEN`, so `npm ci` without the grant doesn't see it.
- **Egress to unknown hosts** (C3). `kiln/egress-guard` in block mode allows only the hosts listed by the job and its components.

**Doesn't protect against:**
- **A `runs: job` component, or code that ran earlier in the job.** Both have the job's full access, as `run:` steps do. **The job stays the boundary** ([secrets.md](secrets.md), section 7). Policy decides who may ship `runs: job` components.
- **A component that sends a secret it was given somewhere it's allowed to.** Only the guard's allowlist limits that, and only by host name.
- **Stolen accounts pushing pipeline changes** (GhostAction, wfx-loot). Release rules on secrets (S4) cover those, not components.

## 2. The manifest

`component.yaml`, at the root of the component's directory or artifact:

```yaml
name: setup-go
description: Install a Go toolchain and put it on PATH
runs: job                          # or container (the default)
entrypoint: bin/setup-go           # relative to the component; a static binary...
# shell: sh                        # ...or a script run by this shell
inputs:
  version: string                  # short form: a type
  version_file: { type: string, default: "", description: Read the version from this file }
outputs:
  version: string
exports:
  path: true                       # may add directories to PATH
  env: [GOROOT, GOTOOLCHAIN]       # may set these variables
needs:
  secrets: []                      # the step must be granted these
  identity: []                     # OIDC audiences the step must be granted
  network: [go.dev, dl.google.com] # recorded in C1, enforced by a guard in C3
requires: [tar]                    # tools the job image must have (runs: job)
cache: never                       # or { by: [inputs, os, arch] }
post:
  entrypoint: bin/cleanup          # runs at the end of the job, even after a failure
examples:
  - with: { version: "1.23.4" }
    expect:
      outputs: { version: "1.23.4" }
```

```yaml
name: slack-notify
runs: container
image: ghcr.io/acme/slack-notify@sha256:…   # a prebuilt image; digest recommended
entrypoint: /usr/local/bin/notify
inputs:  { channel: string, message: string }
outputs: { ts: string }
needs:   { secrets: [SLACK_TOKEN], network: [slack.com] }
```

- **Input types** are the output types (`string`, `bool`, `int`, `list(string)`). An input with no `default` is required.
- **`requires:`** is checked before the step starts (`command -v` in the job container), so a missing `tar` fails clearly instead of halfway through (GitLab Functions users hit this).
- **`cache:`** defaults to `never`. A wrong "pure" default means a skipped deploy (Dagger had to add a compatibility flag after making caching the default). A component with `needs.secrets` or `needs.identity` can't be cached.
- **A `runs: job` entrypoint** is a static binary, or a script with a `shell:` that the image has. That's how one component runs in any image, Alpine included, and later on macOS hosts.
- **Unknown keys are errors,** as in the pipeline file.

## 3. Pipeline syntax

```yaml
jobs:
  build:
    image: debian:12
    steps:
      - id: go
        uses: ./.kiln/components/setup-go
        with:
          version_file: go.mod
      - run: go build ./...                    # PATH and GOROOT come from setup-go
        env:
          GO_VERSION: ${{ steps.go.outputs.version }}
  notify:
    needs: [build]
    steps:
      - uses: ./.kiln/components/slack-notify
        with:
          channel: "#builds"
          message: ${{ "Built " + event.sha }}
        secrets: [SLACK_TOKEN]
```

- **`id:`** names a step for `steps.<id>.outputs.<name>` (KIL-73). Ids are unique within a job and follow the output-name rules.
- **`uses:`** is a local path in C1 (`./` relative to the repo root, and inside the repo) and an OCI reference from C2 (`kiln/setup-go@v1`, `ghcr.io/acme/deploy@v3`).
- **`with:`** values are templates, type-checked against the inputs when the pipeline compiles, CEL expressions included. They may use `steps.<id>.outputs` of earlier steps.
- **A `uses:` step takes** `id`, `name`, `with`, `env`, `dir`, `if`, `secrets`, `identity`, `timeout`, `allow_failure`, `files` and `outputs` (to re-declare a component output as the job's). It never takes `run:`, `image:` or `cache:`: caching is the manifest's to declare.
- **Grants are checked** against `needs:`. A missing secret is a compile error naming the component and the secret. A grant the component doesn't need is allowed: the step may be a wrapper's.

## 4. Inputs, outputs and exports

- **Inputs:**
  - each input is set as `KILN_INPUT_<NAME>` (upper-cased; lists as JSON);
  - each is also written to `$KILN_INPUTS/<name>`;
  - all of them are written together to `$KILN_INPUTS.json`;
  - nothing is ever substituted into a script;
  - secrets never become inputs. They stay files in `$KILN_SECRETS`.
- **Outputs** use the existing `$KILN_OUTPUTS` contract (pipeline-format.md, section 15), declared in the manifest instead of the step.
- **Exports:**
  - the component writes JSON lines to `$KILN_EXPORTS`, like `{"env":"GOROOT","value":"/opt/go"}` or `{"path":"/opt/go/bin"}`;
  - after the step, the engine checks each line against `exports:`. An undeclared name fails the step (`bad_export`), as a bad output does;
  - exports apply to every later step in the job, `post:` included;
  - PATH additions go in front of the PATH the image sets (its `Config.Env`), or the runner's on the host.
- **Checked when the pipeline compiles:**
  - two components in one job exporting the same name;
  - a step's own `env:` setting a name an earlier component exports;
  - exports of `PATH` (only `path: true` may change it), of `KILN_*`, or of the built-in reserved names.
- **Exports that hold a secret** (`exports: { files: [{ path: ~/.npmrc, secret: NPM_TOKEN }] }`):
  - the component writes the file's content to `$KILN_EXPORTS/files/<n>`;
  - the engine keeps it with the job's secrets (the tmpfs on Docker, the 0700 directory on the host);
  - it's placed at its path only before steps granted that secret, and removed after each one;
  - the step running the component must be granted the secret too;
  - masking covers the content as it covers the secret.

## 5. Run modes and executors

**`runs: job`:**
- **Mounting.** At job start, the engine copies each local component's directory out of the source, so a step that edits `.kiln/components/` can't change what runs later. The Docker executor bind-mounts each copy read-only at `/kiln/components/<step>` when it creates the job container; the IR lists them up front.
- **Running.** The entrypoint runs through the same `docker exec` path as `run:` steps, with the step's env, inputs, secrets and identity files.
- **On the host executor** the entrypoint runs from the copy on disk.

**`runs: container`:**
- **Starting.** A new `JobEnv` method starts `docker run` with:
  - the component's image;
  - the workspace at `/workspace`, `.git` read-only, `$KILN_OUTPUTS`, `$KILN_INPUTS` and `$KILN_EXPORTS` mounted;
  - `--network container:<owner>`, the same owner services use (ADR-0016), so service names resolve;
  - a secrets tmpfs and identity files, written by exec before the entrypoint starts, as for the job container;
  - the job's labels and an entry in `Resources`, so leftover clean-up finds it.
- **Exports** reach later steps only as declared, since the container is gone when the step ends.
- **On the host executor** it fails before the job starts, with the reason: the host has no containers.
- **Images:** the image is pulled with the job's other images before the first step, so a pull error is a setup error. C2 pins it by digest.

**Logs, timeouts and cancels** work as for `run:` steps: the same masker, the same PID file for the timeout's signal, and `docker stop` for a component container.

## 6. `post:`

- A step's component `post:` runs after the job's steps, **in reverse order**, whatever happened: after success, failure, timeout or cancel, and after a step was skipped by its `if:` only if the step ran.
- It runs in the component's run mode, with the step's grants and exports, and a grace timeout (30 s by default, `post.timeout` in the manifest).
- Its result is logged, but a failed `post:` doesn't change the job's result unless the job had succeeded. The job then fails with `post` as the reason.
- **On a lost runner** nothing runs. The next job gets a new container anyway.

## 7. Caching

- The step cache key gets the component's content hash (C1) or digest (C2), its inputs, and the image identity it already has.
- Only components that declare `cache: { by: [...] }` are cached, and their outputs and exports are stored with the entry, so a hit restores both.
- A component with secrets or identity is never cached, as today.

## 8. Lock and trust (C2)

- **The artifact:**
  - an OCI image index with one manifest per OS and architecture;
  - the config (`application/vnd.kiln.component.v1+json`) is `component.yaml`;
  - one layer is a tar of the component's files;
  - a `runs: container` component's image is referenced by digest.
- **`kiln.lock`**, at the repo root, records for each component:
  - the reference as written (`kiln/setup-go@v1`);
  - the version it resolved to;
  - the digest and the repository;
  - the signer identity that was verified;
  - the image digest.

  There's no nesting, so the closure is one level deep. The compiler refuses a published component that isn't in the lock. Local components need no entry: the commit pins them.
- **`kiln components update [name]`:**
  - re-resolves and shows the manifest diff, with new secrets, new network hosts and a switch to `runs: job` called out;
  - writes the lock;
  - `--verify` checks the lock is current, for a required check.
- **The tag-move alarm:** a locked version whose tag now points to another digest is an error, not an update.
- **The cooldown:**
  - a third-party version must be 3 days old before `update` takes it;
  - first-party and the org's own components never wait;
  - `--now --reason "…"` skips the wait and records the reason in the lock.
- **Signatures:**
  - Sigstore bundles, stored as OCI referrers;
  - keyless signatures from known issuers (GitHub, GitLab), matched to signer identities with anchored globs, never regexes (Tekton's CVE-2026-25542);
  - or signatures by a key the org lists;
  - an unsigned component is refused, unless policy allows its source unsigned.
- **Policy** lives in `[components]` in the server TOML, which seeds a per-org row in Postgres as other per-org data does (ADR-0011). It moves to the org config repo with KIL-44. It sets:
  - the allowed sources and signers;
  - the `runs: job` allowlist. First-party `kiln/*`, the org's own namespace and local paths are allowed by default; a third-party `runs: job` component needs an entry;
  - the cooldown;
  - blocked versions.
- **Fetching:**
  - the server resolves tags, verifies signatures, and caches the files part of each component by digest;
  - runners fetch it from the server with the job token, as they clone through it (ADR-0014), so registry credentials stay on the server;
  - `runs: container` images are pulled by digest with `docker pull`. Mirroring images through the server comes later.
- **The seal:** a policy can release a secret only to steps running a named, signed component (for example "`PROD_KEY` only to `kiln/deploy`"). On those steps `env:` is refused, so `LD_PRELOAD` or `NODE_OPTIONS` can't turn the trusted component into arbitrary code holding the secret.

## 9. Templates (C3)

```yaml
jobs:
  service:
    uses: acme/templates/go-service@v3
    with:
      go_version_file: go.mod
```

- **Inputs are typed and substituted into IR nodes,** never into text, so an input can't add keys or jobs. Expansion happens when the pipeline compiles.
- **Every expanded job carries an origin** (`acme/templates/go-service@3.1.0`), as cache presets already do. `kiln plan --expand` shows the result.
- **Templates may use step components.** They're locked in the same `kiln.lock`, from local paths or OCI like step components.

## 10. Guards (C3)

```yaml
jobs:
  build:
    guards:
      - uses: kiln/egress-guard@v1
        with: { mode: block, allow: [registry.npmjs.org] }
```

- **Lifetime.** A guard is a `runs: container` component with `lifetime: job`. It starts before the first step and stops after `post:`, using the service code.
- **Privileges.** It gets `CAP_NET_ADMIN` **in the job's own network namespace only**. A job with a guard always gets a namespace of its own, never the host's.
- **DNS.** With `needs: { dns: true }`, the runner points the job's resolver, and with `docker: true` the sidecar daemon's `--dns`, at the guard.
- **Fails closed:**
  - on the host executor, or when the runner can't give what the guard asks for, the job fails before its first step and says why;
  - the run lists the guards that were active.
- **`kiln/egress-guard`** has two modes:
  - `audit` records the hosts each step contacted;
  - `block` allows the union of the job's `allow:` and its components' `network:` lists.
- **The report** is shown by the CLI and the API until the web UI exists.
- **`NET_ADMIN` and `dns`** are allowed only for first-party guards unless policy names others.

## 11. Phases

### Phase C1: The contract and local components
- [ ] Compiler (`crates/kiln-pipeline`):
  - step `id:`, `uses:` and `with:` leave `STEP_FUTURE`;
  - a source loader passed to `compile` reads files at the same commit: the filesystem for `kiln run`, the gix tree for the server (`crates/kiln-server/src/git/fetch.rs`);
  - `component.yaml` is parsed with locations for errors;
  - `with:` is type-checked against the inputs;
  - grants are checked against `needs:`, in `grant_secrets()`;
  - export clashes and reserved names are refused;
  - the origin and content hash are recorded on the step.
- [ ] `steps.<id>.outputs` (KIL-73): a step scope in CEL, and evaluation in the engine at step time for `env:` and `with:`.
- [ ] IR (`proto/kiln/v1/pipeline.proto`):
  - `Step.id`;
  - `Step.component { origin, runs, image, entrypoint, shell, exports, requires, post, content_hash }`;
  - `Step.inputs` (typed templates).
- [ ] Engine (`crates/kiln-engine/src/job.rs`):
  - copy component directories at job start;
  - inputs and the `$KILN_INPUTS` dir;
  - read and check exports, and apply them to later steps (PATH from the image's `Config.Env`);
  - secret-tied file exports, placed per granted step;
  - `post:` in reverse order with a grace timeout;
  - cache keys.
- [ ] Executors (`crates/kiln-executor`):
  - read-only component mounts on the job container;
  - the `runs: container` path (`docker run` with the job's mounts, `--network container:<owner>`, a secrets tmpfs, labels and `Resources`);
  - the `requires:` check;
  - `runs: container` refused on the host executor.
- [ ] CLI: `kiln component init <dir> [--runs job|container]` and `kiln component test <dir>`, which runs `examples:` through the engine and checks outputs and exports.
- [ ] Kiln's own pipeline uses a local `runs: job` component. `docs/examples/` gets a `runs: container` component with a secret.
- [ ] Docs: pipeline-format.md section 10, the reference, and ADR-0006 where it changes.

**Done when:**
- a local `runs: job` component sets PATH and an env var that the next `run:` step sees;
- a local `runs: container` component reads its secret and writes an output that `steps.<id>.outputs` reads in a later step's `env:`;
- `post:` runs after a failing step;
- a secret-tied `.npmrc` is present only in granted steps;
- the same pipeline passes in `kiln run` and on a runner;
- the compile errors have tests.

### Phase C2: Publishing, lock and trust
- [ ] The artifact format, and `kiln component publish` (push, attach the signature).
- [ ] `kiln.lock`, the compiler's check against it, and `kiln components update` (diff, tag-move alarm, cooldown, `--now --reason`, `--verify`).
- [ ] Server:
  - registry credentials (top-level `registries:` in the pipeline, plus server config);
  - a resolver on `oci-client`;
  - verification on `sigstore-verify`;
  - the per-org policy from `[components]`;
  - the artifact cache by digest and a runner endpoint;
  - the seal on identity-released steps.
- [ ] Runner: fetch components by digest from the server, and pull images by digest.
- [ ] The `kiln-components` repo:
  - `setup-go`, `npm-auth`, `oci-login` (`post:` logs out) and `maven-settings` (`runs: job`);
  - `slack-notify` (`runs: container`);
  - `aws-credentials` and `vault` on OIDC identity (S6);
  - the cache presets move here.
- [ ] Docs: the lock format (for a Renovate manager), policy in self-hosting.md.

**Done when:**
- Kiln's own pipeline uses `kiln/setup-go` from a registry, locked by digest;
- a tag moved in a test registry stops `update` with the alarm;
- a version under 3 days old isn't taken;
- an unsigned or wrongly signed component is refused;
- a runner with no registry access runs the job.

### Phase C3: Templates and the egress guard
- [ ] Templates: job-level `uses:` and `with:`, structural expansion with origins, `kiln plan --expand`, locked like step components.
- [ ] Guards: `guards:`, `lifetime: job`, `NET_ADMIN` in the job's own namespace, `dns: true` (job resolver and dind `--dns`), failing closed, and the active guards listed on the run.
- [ ] `kiln/egress-guard`: a DNS proxy plus nftables in the namespace; audit and block modes; the per-step hosts report in the CLI and API.

**Done when:**
- a repo's jobs come from a template, and `kiln plan --expand` shows them with origins;
- in block mode, a job's `curl` to an unlisted host fails and an allowed one works, also from a `docker: true` container;
- audit mode lists the hosts;
- a guard on the host executor fails the job before it starts.

## 12. Not in milestone 3

- Building a local component's Dockerfile on the runner.
- `forge:` grants: forge calls through Kiln's API, with a short-lived token per step.
- The `runs: wasm` spike (setup-go as a WASI component, with the allowlist enforced without containers).
- A Kiln-run Fulcio, for keyless signing of components built on Kiln.
- Nesting step components (capped at 3 levels if it ever comes).
- Required templates and required guards: org policy that says which jobs must come from a template or run a guard. They come with environments in milestone 4.
- Root for components (`needs: { root: true }`), only on pools that give each job its own VM.
- Mirroring images through the server.
- A Renovate manager for `kiln.lock`, upstream.

## 13. Left for the team to settle while building

- How `kiln component test` provides secrets to examples (probably `--secret`, as in `kiln run`).
- Whether `post:` gets the job's result as an input.
- The exact JSON shape of `$KILN_EXPORTS` lines, and whether `files` exports without a secret are needed.
- The guard's firewall: nftables or iptables-legacy, depending on what the runner hosts' kernels have.
