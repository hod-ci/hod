# Components (milestone 3): design and phases

Tracks the components work for milestone 3 (ARCHITECTURE.md, Milestones; KIL-96). Components are how Kiln reuses steps and jobs, in place of GitHub actions (ADR-0004). Kiln's first-party setup and auth logic ships as components too (ADR-0005, ADR-0006). Planned 2026-11-27 from the research in [docs/research/components.md](../research/components.md): prior art, StepSecurity harden-runner read from source, and the 2025–2026 incidents. Phase C1 (local components) was built on 2026-11-27 and 2026-11-28; C2 (publishing, the lock, trust and the first-party set) was built on 2026-11-28; C3 isn't built yet.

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

Decided for C1 on 2026-11-27, after more research ([research](../research/components.md), "C1 deep-dive"):
- **Hook variables can never be exported**, even when declared: `LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `NODE_OPTIONS`, `PYTHONSTARTUP`, `PERL5OPT`, `RUBYOPT`, `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `GIT_SSH_COMMAND`, `PROMPT_COMMAND` and the like. GitHub refuses only `NODE_OPTIONS`, and `LD_PRELOAD` written to `GITHUB_ENV` still hijacks later steps there.
- **A `runs: container` component runs as the job's step user,** so the files it writes match the job's. `user: root` in the manifest opts into root. GitHub's Docker actions run as root, which leaves root-owned files in the workspace.
- **`steps.<id>.outputs` and `steps.<id>.result` work in later steps' `env:`, `with:` and `if:`,** so a step's `if:` and env are evaluated when the step is reached.
- **Credential files go where the tools look** (`~/.npmrc`, `~/.docker/config.json`), but only while a step granted the secret runs. Host runners should run as a dedicated system user, as Buildkite's and GitLab's packages do.
- **`post:` runs after a failure or a job timeout too.** It runs beyond the job's timeout, with its own timeout of 5 minutes by default. After a run cancel it doesn't yet (KIL-125).

Decided for C2 on 2026-11-28, after more research ([research](../research/components.md), "C2 deep-dive"):
- **A version's age is the verified signature's time:** Rekor's integrated time under its SET, or an RFC 3161 timestamp. A signature without one (a key signature with no log entry) counts from when this server first saw the digest. The `org.opencontainers.image.created` annotation is never used: the publisher writes it, so it can be backdated. OCI registries keep no push time, and Renovate's `minimumReleaseAge` has one only for Docker Hub.
- **Names:** only `kiln/` is built in (the first-party registry). Org policy can add prefixes (`acme/` → `registry.acme.com/ci`). Any other component is a full reference with a host (`ghcr.io/x/deploy@v3`); there's no default registry for bare names, which is Docker Hub's typosquatting pattern.
- **Versions:** `@v1`, `@v1.4` and `@v1.4.2` (the `v` optional) take the highest exact semver tag in range, as GitLab's catalog does. Pre-releases only when written in full. Floating tags in the registry are ignored.
- **The CLI goes through the server** for `kiln components update` and `kiln run` when it's logged in, so it gets the org's policy and registry credentials. Without a server, it talks to the registry with `~/.docker/config.json` and checks the signer recorded in the lock.
- **One manifest per component,** not an image index: no planned component has per-platform files. An index can come later without changing references.
- **`kiln component publish`** signs with a P-256 key (`--key`) or not at all (`--no-sign`). Keyless signatures are made with `cosign sign` (v3) in GitHub or GitLab CI; Kiln verifies both. `--keyless` comes later.
- **The first-party set lives in `components/` in the Kiln repo,** tagged `<name>/vX.Y.Z`, published by Kiln's own pipeline and signed with a Kiln project key whose public half is built into Kiln. Rotating it takes a Kiln release.
- **Pipeline `registries:`** (credentials for private job, service and component images) is not in C2. Components need only the server's registry credentials, since runners fetch them through the server.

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
cache: never                       # or { inputs: [go.mod, "**/*.go"] }
post:
  entrypoint: bin/cleanup          # runs at the end of the job, even after a failure or timeout
  timeout: 5m                      # the default
examples:
  - with: { version: "1.23.4" }
    expect:
      outputs: { version: "1.23.4" }
```

```yaml
name: slack-notify
runs: container
image: ghcr.io/acme/slack-notify@sha256:…   # required; a prebuilt image that has sh; digest recommended
entrypoint: /usr/local/bin/notify
# user: root                       # default: the job's step user
inputs:  { channel: string, message: string }
outputs: { ts: string }
needs:   { secrets: [SLACK_TOKEN], network: [slack.com] }
```

- **Input types** are the output types (`string`, `bool`, `int`, `list(string)`). An input with no `default` is required.
- **`requires:`** is checked before the step starts (`command -v` in the job container), so a missing `tar` fails clearly instead of halfway through (GitLab Functions users hit this).
- **`cache:`** defaults to `never`. A wrong "pure" default means a skipped deploy (Dagger had to add a compatibility flag after making caching the default). A component with `needs.secrets` or `needs.identity` can't be cached.
- **A `runs: job` entrypoint** is a static binary, or a script with a `shell:` that the image has. That's how one component runs in any image, Alpine included, and later on macOS hosts.
- **`$KILN_COMPONENT_DIR`** is the component's own directory, read-only, so an entrypoint can find its files.
- **`runs: container` needs `image:`,** and the image needs `sh`: Kiln writes secrets and runs the entrypoint through it, as in the job container.
- **Symlinks** resolve inside the repository, the same way in `kiln run`, on the server and on a runner (`kiln_pipeline::files::resolve`). A link inside the component stays a link in its copy. One pointing elsewhere in the repository, such as `common.sh -> ../../scripts/common.sh`, is followed when the job starts and its target copied in, since only the component's directory is mounted. One that leaves the repository (absolute, or `..` past the root), or points at nothing, is a compile error naming the link. The component's directory and its `component.yaml` may be links too.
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

- **`id:`** names a step for `steps.<id>.outputs.<name>` and `steps.<id>.result` (KIL-73) in later steps' `env:`, `with:` and `if:`. Ids are unique within a job and follow the output-name rules. `result` is `success`, `failure`, `skipped` or `cancelled`, taken before `allow_failure` (GitHub's `outcome`); a cached step is `success`. Since a failed step skips the ones after it, `failure` is only seen after `allow_failure` steps and in `post:`.
- **`uses:`** is a local path in C1 (`./` relative to the repo root, and inside the repo) and an OCI reference from C2 (`kiln/setup-go@v1`, `ghcr.io/acme/deploy@v3`).
- **`with:`** values are templates, type-checked against the inputs when the pipeline compiles, CEL expressions included. They may use `steps.<id>.outputs` of earlier steps.
- **A `uses:` step takes** `id`, `name`, `with`, `env`, `dir`, `if`, `secrets`, `identity`, `timeout`, `allow_failure`, `files` and `outputs` (to re-declare a component output as the job's). It never takes `run:`, `image:` or `cache:`: caching is the manifest's to declare. Nor `push:` for now (decided 2026-11-28): push grants would go to the component's code; push from a `run:` step until a publishing component needs it.
- **Grants are checked** against `needs:`. A missing secret is a compile error naming the component and the secret. A grant the component doesn't need is allowed: the step may be a wrapper's.

## 4. Inputs, outputs and exports

- **Inputs:**
  - each input is set as `KILN_INPUT_<NAME>` (upper-cased; lists as JSON);
  - each is also written to `$KILN_INPUTS/<name>`;
  - all of them are written together to `$KILN_INPUTS.json`;
  - nothing is ever substituted into a script;
  - secrets never become inputs. They stay files in `$KILN_SECRETS`.
- **Input names** follow the output-name rules (letters, digits and `_`), so `KILN_INPUT_<NAME>` is always a valid shell name. GitHub keeps hyphens in `INPUT_<NAME>`, which bash can't read. Required inputs are enforced when the pipeline compiles; GitHub doesn't enforce `required`.
- **Outputs** use the existing `$KILN_OUTPUTS` contract (pipeline-format.md, section 15), declared in the manifest instead of the step. Each component step gets a `$KILN_OUTPUTS` of its own, since two components may both output `version`. Later steps read them as `steps.<id>.outputs`, and a step's `outputs:` re-declares one as the job's.
- **Exports:**
  - the component writes JSON lines to `$KILN_EXPORTS`, like `{"env":"GOROOT","value":"/opt/go"}` or `{"path":"/opt/go/bin"}`;
  - after the step, the engine checks each line against `exports:`. An undeclared name fails the step (`bad_export`), as a bad output does;
  - exports apply to every later step in the job, `post:` included;
  - PATH additions go in front of the container's own `$PATH`, read once per job, or Docker's default PATH when the image sets none (GitHub's runner loses `sh` there, actions/runner#3210). On the host they go in front of the runner's PATH.
- **Checked when the pipeline compiles:**
  - two components in one job exporting the same name;
  - the job's `env:`, or a later step's, setting a name a component exports (or `PATH` when one exports `path: true`);
  - exports of `PATH` (only `path: true` may change it), of `KILN_*`, of the built-in reserved names, or of hook variables (`LD_*`, `DYLD_*`, `BASH_ENV`, `NODE_OPTIONS` and the like).
- **Exports that hold a secret** (`exports: { files: [{ name: npmrc, path: ~/.npmrc, secret: NPM_TOKEN }] }`):
  - the component writes the file's content to `$KILN_EXPORT_FILES/<name>`;
  - the engine keeps it with the job's secrets (the tmpfs on Docker, the 0700 directory on the host);
  - it's placed at its path (`~` is the step's home) only before steps granted that secret, as a writable copy with mode 0600, since `docker` writes to its config. A file already there is moved aside and put back after the step;
  - it's removed after each one, whether the step passed, failed or was cancelled;
  - the step running the component must be granted the secret too;
  - masking covers the content as it covers the secret.
- **Any path under `~/` is allowed,** decided 2026-11-28. Hook variables are refused as exports, but files aren't: a credential component may need `~/.gitconfig` (`insteadOf` or a credential helper for private git dependencies), and a deny-list of files would never be complete. A file can carry code that later steps run, such as a `.bashrc`, or a `.gitconfig` with `core.sshCommand`, but only in steps granted its secret. A local component is the repository's own code anyway; for third-party components, C2's update diff and org policy flag `exports: files` paths.
- **Where a tool reads its credentials from the environment,** prefer that: `${NPM_TOKEN}` in `~/.npmrc`, `${env.X}` in Maven's `settings.xml`, `CARGO_REGISTRIES_<NAME>_TOKEN`. The config file then holds no secret, and the secret is mapped to an env var only in granted steps.

## 5. Run modes and executors

**`runs: job`:**
- **Mounting.** At job start, the engine copies each local component's directory out of the source, so a step that edits `.kiln/components/` can't change what runs later. The Docker executor bind-mounts each copy read-only at `/kiln/components/<step>` when it creates the job container; the IR lists them up front.
- **Running.** The entrypoint runs through the same `docker exec` path as `run:` steps, with the step's env, inputs, secrets and identity files.
- **On the host executor** the entrypoint runs from the copy on disk.

**`runs: container`:**
- **Starting.** A new `JobEnv` method starts the component's container the way the job container is started, holding it with `sh`, then execs the entrypoint in it, and removes it after. The container gets:
  - the component's image;
  - the workspace at `/workspace`, `.git` read-only, and the step's outputs, inputs and exports directories;
  - the job's step user (`--user uid:gid`), unless the manifest says `user: root`;
  - `--network container:<owner>`, the same owner services use (ADR-0016), so service names resolve;
  - a secrets tmpfs and identity files, written by exec before the entrypoint starts, as for the job container;
  - the job's labels and an entry in `Resources`, so leftover clean-up finds it.
- **Exports** reach later steps only as declared, since the container is gone when the step ends.
- **On the host executor** it fails before the job starts, with the reason: the host has no containers.
- **Images:** the image is pulled with the job's other images before the first step, so a pull error is a setup error. C2 pins it by digest.

**Logs, timeouts and cancels** work as for `run:` steps: the same masker, the same PID file for the timeout's signal. A cancel removes the component's container with the job's.

## 6. `post:`

- **When:** a component's `post:` runs after the job's steps, **in reverse order**, if its own step started. It runs whatever happened next: success, failure, a step or job timeout, or `fail_fast`; after a run cancel, which removes the job's containers, it is skipped for now (KIL-125). A timeout's `KILN_JOB_STATUS` is `cancelled`. A step skipped by its `if:`, or never reached, has no post.
- **Timeouts and cancels stop only the running step** when the job has posts; the job's container stays until the posts are done. Posts run beyond the job's timeout, as GitHub's do (GitLab's `after_script` has to fit inside it). A second Ctrl-C in `kiln run` removes everything at once.
- **How:** in the component's run mode, with the step's grants, file exports and every export, plus `KILN_JOB_STATUS` (`success`, `failure` or `cancelled`), and a timeout of its own (5 minutes by default, `post.timeout`).
- **Result:** logged as a step of its own (`post: <name>`). A failed `post:` doesn't change the job's result unless the job had succeeded; the job then fails with `post` as the reason.
- **On a lost runner** nothing runs. The next job gets a new container anyway.

## 7. Caching

- The step cache key gets the component's content hash (C1, computed by the engine from the snapshot it runs) or digest (C2), its inputs, and the image identity it already has.
- Only components that declare `cache: { inputs: [...] }` are cached: the files those globs match are part of the key, as for a step's `cache:`. Their outputs and exports are stored with the entry, so a hit restores both. A `post:` is never cached.
- A component with secrets or identity is never cached, as today.

## 8. Lock and trust (C2)

- **The artifact:**
  - one OCI manifest with `artifactType: application/vnd.kiln.component.v1`;
  - the config (`application/vnd.kiln.component.config.v1+yaml`) is `component.yaml`;
  - one layer is a tar of the component's files, built the same way every time (sorted, mtime 0, modes and links kept);
  - a `runs: container` component's image is pinned by digest when it's published.
- **`kiln.lock`**, at the repo root, records for each component:
  - the reference as written (`kiln/setup-go@v1`);
  - the version it resolved to;
  - the digest and the repository;
  - the signer identity that was verified;
  - the image digest.

  There's no nesting, so the closure is one level deep. The compiler refuses a published component that isn't in the lock. Local components need no entry: the commit pins them.
- **`kiln components update [name]`:**
  - re-resolves and shows the manifest diff, with new secrets, new network hosts, new or changed `exports: files` paths and a switch to `runs: job` called out;
  - writes the lock;
  - `--verify` checks the lock is current, for a required check.
- **The tag-move alarm:** a locked version whose tag now points to another digest is an error, not an update.
- **The cooldown:**
  - a third-party version must be 3 days old before `update` takes it;
  - first-party and the org's own components never wait;
  - `--now --reason "…"` skips the wait and records the reason in the lock.
- **Signatures:**
  - Sigstore bundles (v0.3, a DSSE statement whose subject is the manifest digest, as cosign v3 writes), stored as OCI referrers, with the referrers tag (`sha256-<hex>`) kept too on registries without the referrers API (GHCR);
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

### Phase C1: The contract and local components (done 2026-11-28)
- [x] Compiler (`crates/kiln-pipeline`): step `id:`, `uses:` and `with:`; a `Files` loader (`compile_with_files`: `FsFiles` for `kiln`, `MapFiles` with the fetched tree for the server, `git/fetch.rs`); `component.yaml` read with its own path in diagnostics (`compile/component.rs`); `with:` typed against the inputs, defaults filled in; `needs:` checked against the grants; exports checked against each other, `env:`, and the hook-variable list (`export_problem`).
- [x] `steps.<id>.outputs` and `steps.<id>.result` (KIL-73): a step's `if:` and env are evaluated when it is reached (`StepEval`); the server releases secrets to a step whose `if:` reads earlier steps.
- [x] IR: `Step.id`, `Step.component`, `Step.with`; reason codes `bad_export` and `post`; `jobs.post_ms`.
- [x] Engine (`crates/kiln-engine/src/component.rs`, `job.rs`): copies at job start, inputs three ways, per-step outputs, exports with PATH built on the container's own, secret-tied file exports, `post:` in reverse order, component cache keys.
- [x] Executors: read-only mounts at `/kiln/components/<n>`, `/kiln/steps`, `run_component` (`runs: container`), `base_path`, exported files, `stop_step`.
- [x] CLI: `kiln component init` and `kiln component test`.
- [x] Kiln's own pipeline uses `.kiln/components/install-squawk` (`runs: job`, PATH export); `docs/examples/components/notify` is a `runs: container` component with a secret.

What C1 left for later:
- **Posts after a run cancel** (Ctrl-C, or a cancel from the server): the first signal still removes the job's containers, so posts are skipped then (KIL-125). They run after failures, timeouts and `fail_fast`.
- **Exported files are for `runs: job` components only:** a `runs: container` component's files would go away with its container.
- **Identity for `runs: container` components:** tokens are delivered into the job's container; a `runs: container` step that is granted identity fails with a message, for now.
- **Building a local component's Dockerfile** (KIL-115).

### Phase C2: Publishing, lock and trust (built 2026-11-28)
- [x] The artifact format, and `kiln component publish` (push, attach the signature): `crates/kiln-oci` (references, versions, the artifact, registries through `oci-client`, key signing and verification of key and keyless bundles through `sigstore-verify`), `kiln component publish --key | --no-sign`. Tested against zot (referrers API) and registry:3 (the referrers tag).
- [x] `kiln.lock` (`crates/kiln-pipeline/src/lock.rs`), the compiler's check against it (`compile_with_published`, IR `Component.published`), and `kiln components update` (diff, tag-move alarm, cooldown, `--now --reason`, `--verify`), without a server so far: registries directly, `kiln/` verified with the project key, third-party signers with `--signer`. `kiln run` fetches locked digests into `<cache>/components/`, pruned after 7 days unused. The digest pins the content, so a run doesn't re-verify the signature.
- [x] Server (built 2026-11-28):
  - registry credentials in the server config (`[[components.registries]]`);
  - a resolver on `oci-client`;
  - verification on `sigstore-verify`;
  - the per-org policy from `[components]`;
  - the artifact cache by digest and a runner endpoint;
  - the seal: a secret set with `--component kiln/deploy` goes only to steps running it, and those steps can't set `env:` or `dir:` (reason code `config`); refused at assignment;
  - the CLI through the server when logged in: `POST /orgs/{org}/components/resolve` for `kiln components update`, `GET /orgs/{org}/components/{digest}/files` for `kiln run`.
- [x] Runner: fetch components by digest from the server, and pull images by digest. The files come through the assignment (`JobAssignment.components`, presigned blob URLs, checked against their SHA-256), so a runner never talks to a component's registry.
- [x] `components/` in the Kiln repo (components/README.md):
  - `install-release`, `setup-go`, `npm-auth`, `oci-login` and `maven-settings` (`runs: job`). The credential files are exported tied to their secret, so removing them after each granted step is oci-login's logout;
  - `slack-notify` (`runs: container`);
  - `aws-credentials` on OIDC identity (S6): web-identity env for the AWS SDKs. `vault` needs exports tied to an identity grant (KIL-131);
  - every example passes `kiln component test`; the offline ones run in `just test`;
  - a `publish-components` job publishes `components/<name>` on a `<name>/v1.2.0` tag;
  - the cache presets move here later (KIL-129): they're Rust today.
- [x] Docs: the lock format ([docs/reference/lock.md](../reference/lock.md), for a Renovate manager), `[components]` in [self-hosting.md](../self-hosting.md).

**Done when** (status 2026-11-28):
- [ ] Kiln's own pipeline uses `kiln/install-release` from a registry, locked by digest, in place of install-squawk and the cargo-deny and nextest scripts. This waits for publishing to ghcr.io and the real project key (KIL-130); the same path is tested end to end against zot;
- [x] a tag moved in a test registry stops `update` with the alarm;
- [x] a version under 3 days old isn't taken;
- [x] an unsigned or wrongly signed component is refused;
- [x] a runner with no registry access runs the job.

What C2 left for later:
- **Publishing the first-party set** and the real project key (KIL-130). `KILN_PROJECT_KEY` is a placeholder whose private half was thrown away.
- **`kiln/vault`** (KIL-131).
- **`publish --keyless`** (KIL-126), pipeline `registries:` (KIL-127), per-platform artifacts (KIL-128), presets as components (KIL-129).
- **Credential helpers:** the CLI reads `~/.docker/config.json` `auths` only, not `credsStore` or `credHelpers`; `KILN_REGISTRY_AUTH` covers one host.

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
- `kiln component publish --keyless` (KIL-126); until then keyless signatures come from `cosign sign`.
- Pipeline `registries:` for private job, service and component images (KIL-127).
- Per-platform component artifacts in an image index (KIL-128).
- The cache presets as published data in `components/` (KIL-129).

## 13. Left for the team to settle while building

- How `kiln component test` provides secrets to examples (probably `--secret`, as in `kiln run`).
- Whether `post:` gets the job's result as an input.
- The exact JSON shape of `$KILN_EXPORTS` lines, and whether `files` exports without a secret are needed.
- The guard's firewall: nftables or iptables-legacy, depending on what the runner hosts' kernels have.
