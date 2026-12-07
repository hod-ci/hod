# Components (milestone 3): design and phases

Tracks the components work for milestone 3 (ARCHITECTURE.md, Milestones; KIL-96). Components are how Hod reuses steps and jobs, in place of GitHub actions (ADR-0004). Hod's first-party setup and auth logic ships as components too (ADR-0005, ADR-0006). Planned 2026-11-27 from the research in [design/research/components.md](research/components.md): prior art, StepSecurity harden-runner read from source, and the 2025–2026 incidents. Phase C1 (local components) was built on 2026-11-27 and 2026-11-28; C2 (publishing, the lock, trust and the first-party set) was built on 2026-11-28; C3 (templates and the egress guard) was planned on 2026-11-28 and isn't built yet.

Decided with the user on 2026-11-27:
- **Three phases.**
  - **C1:** the contract and local components.
  - **C2:** publishing, `hod.lock`, trust and the first-party set.
  - **C3:** templates and the egress guard.
- **Two run modes, declared in the manifest:**
  - `runs: container`, the default: the component gets a container of its own, with the job's workspace mounted;
  - `runs: job`: it runs inside the job's container, for setup and auth components that change the job.

  WASM is a spike later.
- **Sources:**
  - local paths (`./.hod/components/<name>`);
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

Decided for C1 on 2026-11-27, after more research ([research](research/components.md), "C1 deep-dive"):
- **Hook variables can never be exported**, even when declared: `LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `NODE_OPTIONS`, `PYTHONSTARTUP`, `PERL5OPT`, `RUBYOPT`, `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `GIT_SSH_COMMAND`, `PROMPT_COMMAND` and the like. GitHub refuses only `NODE_OPTIONS`, and `LD_PRELOAD` written to `GITHUB_ENV` still hijacks later steps there.
- **A `runs: container` component runs as the job's step user,** so the files it writes match the job's. `user: root` in the manifest opts into root. GitHub's Docker actions run as root, which leaves root-owned files in the workspace.
- **`steps.<id>.outputs` and `steps.<id>.result` work in later steps' `env:`, `with:` and `if:`,** so a step's `if:` and env are evaluated when the step is reached.
- **Credential files go where the tools look** (`~/.npmrc`, `~/.docker/config.json`), but only while a step granted the secret runs. Host runners should run as a dedicated system user, as Buildkite's and GitLab's packages do.
- **`post:` runs after a failure or a job timeout too.** It runs beyond the job's timeout, with its own timeout of 5 minutes by default. After a run cancel it doesn't yet (KIL-125).

Decided for C2 on 2026-11-28, after more research ([research](research/components.md), "C2 deep-dive"):
- **A version's age is the verified signature's time:** Rekor's integrated time under its SET, or an RFC 3161 timestamp. A signature without one (a key signature with no log entry) counts from when this server first saw the digest. The `org.opencontainers.image.created` annotation is never used: the publisher writes it, so it can be backdated. OCI registries keep no push time, and Renovate's `minimumReleaseAge` has one only for Docker Hub.
- **Names:** only `hod/` is built in (the first-party registry, `registry.hod.sh/c/<name>`, which fronts GHCR, proxying manifests and redirecting blobs to storage, and stores nothing). Org policy can add prefixes (`acme/` → `registry.acme.com/ci`). Any other component is a full reference with a host (`ghcr.io/x/deploy@v3`); there's no default registry for bare names, which is Docker Hub's typosquatting pattern.
- **Versions:** `@v1`, `@v1.4` and `@v1.4.2` (the `v` optional) take the highest exact semver tag in range, as GitLab's catalog does. Pre-releases only when written in full. Floating tags in the registry are ignored.
- **The CLI goes through the server** for `hod component update` and `hod local run` when it's logged in, so it gets the org's policy and registry credentials. Without a server, it talks to the registry with `~/.docker/config.json` and checks the signer recorded in the lock.
- **One manifest per component,** not an image index: no planned component has per-platform files. An index can come later without changing references.
- **`hod component publish`** signs with a P-256 key (`--key`) or not at all (`--no-sign`). Keyless signatures are made with `cosign sign` (v3) in GitHub or GitLab CI; Hod verifies both. `--keyless` comes later.
- **The first-party set lives in `components/` in the Hod repo,** tagged `<name>/vX.Y.Z`, published by Hod's own pipeline and signed with a Hod project key whose public half is built into Hod. Rotating it takes a Hod release.
- **Pipeline `registries:`** (credentials for private job, service and component images) is not in C2. Components need only the server's registry credentials, since runners fetch them through the server.

Decided for C3 on 2026-11-28, after more research ([research](research/components.md), "C3 deep-dive: templates" and "C3 deep-dive: the egress guard"):
- **A template makes any number of jobs.** Each is named `<key>/<job>`, even when there's only one, like job groups ([ADR-0022](adr/0022-job-groups.md)), and `needs: [<key>]` means all of them, as with a matrix key.
- **Next to `uses:`, a caller may set only `needs`, `if`, `matrix`, `with` and `secrets`.** Nothing is merged into the template's jobs (GitLab's deep merge silently replaces lists). Anything else a template wants to vary, it exposes as an input.
- **A `steps` input type,** placed in the template's steps with `- steps: ${{ inputs.<name> }}`, as Azure's `stepList` and CircleCI's `steps` are. That's how a platform template sets up, runs the caller's steps, then scans.
- **Secrets are mapped, never inherited.** A template's grants use the template's own names, and the caller maps them to the org's (`secrets: {registry: CRATES_TOKEN}`). An unmapped name is a compile error. GitHub's `secrets: inherit` passes every secret, even ones the template never declared.
- **No nesting:** a template uses step components, not other templates.
- **No structural conditionals:** inputs can't add or drop jobs or steps (Azure's `${{ if }}` and `${{ each }}`). A template varies through `if:` on its jobs and steps and through `steps` inputs, so `hod plan --expand` shows the same jobs for every caller.
- **A template is a `component.yaml` with `jobs:`** in place of `runs:`, locked, published and signed exactly as a step component.
- **A guard is the job's gateway,** not a peer in its network namespace. With `docker: true` the job shares the namespace of a privileged dind sidecar, and a privileged container started there flushed a guard's firewall rules in a test. The job goes on a network of its own with the guard as its only route out, and the guard filters in its own namespace.
- **Block mode** allows addresses from the guard's own DNS answers, and on TCP 443 and 80 also checks the TLS SNI or the `Host` header against the allowlist. UDP 443 is refused, so QUIC falls back to TCP. TLS isn't intercepted, so domain fronting and Encrypted Client Hello are documented limits.
- **The guard is the job's only resolver.** In block mode a name that isn't allowed is refused, so DNS exfiltration through a public resolver (harden-runner's CVE-2026-32946 and -32947) has nowhere to go.
- **`hod/egress-guard` is one Rust binary** in the Hod repo, published as a first-party component.
- **Allowed hosts:**
  - the job's `allow:` plus its components' `network:` lists, with nothing implicit;
  - presets for common groups (`preset:npm`);
  - `*.example.com` matches subdomains only.
- **A per-step report:** the runner matches the guard's connection log to the steps by time. Audit mode ends with an `allow:` list to paste.
- **Blocked connections are rejected,** not dropped, so tools fail fast.
- **A guard asks for `needs: { gateway: true }`.** Only first-party guards get it unless policy names others, and a job has at most one gateway guard.

Decided on 2026-12-02, after a security audit of the components runtime:
- **A `runs: container` component exports nothing** (no `path:`, `env:` or `files:`). Its own files go away with its container, so an exported PATH or variable could only point later steps at the workspace: the job's power without the `runs: job` policy entry. Values reach later steps as outputs, mapped by the steps that want them (`env: { X: ${{ steps.<id>.outputs.x }} }`), as Tekton results, Woodpecker plugins and Concourse outputs work. GitHub lets Docker actions write `GITHUB_ENV` and `GITHUB_PATH`.
- **The seal holds only for `runs: container` components, and their steps run in a clean environment:** Hod's own variables, the step's inputs and grants, and the image's own PATH; none of the job's `env:` or earlier exports. The assignment marks sealed secrets (`SecretValue.sealed`).
- **The export deny-list stays a deny-list,** since it now guards only `runs: job` components, which have the job's access anyway. It gained configuration and program variables (`HOME`, `KUBECONFIG`, `DOCKER_CONFIG`, `npm_config_*`, `GOFLAGS`, `RUSTC_WRAPPER`, `GIT_PROXY_COMMAND` and the like).
- **The update diff** also calls out new exported variables and a new `path: true`.

Decided on 2026-12-03, after the seal was found to pin the code and not the destination. Prior art: Vault policies pin request parameters (`allowed_parameters`). Azure Pipelines lets a service connection require a protected template, whose parameters are restricted with `values:`. GitLab inputs have author-side `options` and `regex`. CircleCI context restrictions read pipeline values but not parameters. Fermyon Spin's `allowed_outbound_hosts` takes `{{ variable }}` templates, resolved at load:
- **The seal pins where a secret goes, not only which code gets it.** A component marks the inputs that say where it sends what it's given: `destination: true` on a string input such as a registry, a role or a URL. Under the seal, each destination, and every input the secret pins, must hold a value the secret pins (`hod secret set NAME --component C --with registry=https://npm.acme.internal/`, exact values, repeatable). A destination with no pin takes only the manifest's default. A destination with neither is refused, so the default is safe for public endpoints, and an internal one needs one pin. A value that reads earlier steps can't be checked when the job is assigned, so it's refused.
- **`needs.network` may name an input:** `inputs.<name>` is the host of the input's value (a URL's host, or a bare host name), resolved when the job starts. A `with:` for it that reads earlier steps is a compile error. Together with the pins, the registry an admin pins is the one host the component opens: destination and egress agree, and both are admin-set.
- **Killing processes earlier steps left running** (`isolate: true`) waits in KIL-214. Sealed steps run in their own PID namespace, so leftovers can't read their secrets.

Each phase ends with something that runs. After every phase, `just test` (with `HOD_REQUIRE_DOCKER` and `HOD_REQUIRE_DB` on) and `hod local run --network host` on Hod's own pipeline must pass.

## 1. What this protects, and what it doesn't

**Protects against:**
- **Injection through inputs.** Inputs reach code as env vars and files, never as script text (GitHub's `${{ inputs.x }}` in `run:`, GitLab's `$[[ ]]`).
- **A tag repointed upstream** (tj-actions in 2025; trivy-action in 2026, where 75 of its 76 tags were force-pushed). Pipelines use digests from `hod.lock`, so a moved tag changes nothing. `hod component update` reports the move as a probable compromise instead of taking it (C2).
- **A malicious new version** that looks like a normal release. A 3-day cooldown holds third-party versions back, and the update diff calls out new secrets, new hosts and a switch to `runs: job` (C2).
- **Earlier steps reading a component's secret.** A `runs: container` component runs in its own container and PID namespace. Processes left behind by earlier steps can't read its environment or memory. A sealed one (section 8) also gets none of the job's `env:` or earlier exports, so the pipeline can't steer it with `LD_PRELOAD`, `HOME` or a PATH of its choosing.
- **Install scripts stealing registry credentials, in steps without the grant.** The `.npmrc` that `npm-auth` writes is only there during the steps granted `NPM_TOKEN`, so `npm ci` without the grant doesn't see it. A process an earlier step left running can still read it while a granted step runs (Hod warns of such processes); only the seal, with a `runs: container` component, keeps a secret from the job's other code.
- **Egress to unknown hosts** (C3). `hod/egress-guard` in block mode is the job's only route out, and allows only the hosts listed by the job and its components, also from containers started with `docker: true`.

**Doesn't protect against:**
- **A `runs: job` component, or code that ran earlier in the job.** Both have the job's full access, as `run:` steps do. **The job stays the boundary** ([secrets.md](secrets.md), section 7). Policy decides who may ship `runs: job` components.
- **A component that sends a secret it was given somewhere it's allowed to.** Under the seal, the component's destination inputs take only the values the secret pins, or their defaults (section 8). Otherwise only the guard's allowlist limits where it sends, and only by host name.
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
  mirror: { type: string, default: "https://go.dev/dl/", destination: true }  # where it sends things: pinned under the seal
outputs:
  version: string
exports:
  path: true                       # may add directories to PATH
  env: [GOROOT, GOTOOLCHAIN]       # may set these variables
needs:
  secrets: []                      # the step must be granted these
  identity: []                     # OIDC audiences the step must be granted
  network: [dl.google.com, inputs.mirror] # enforced by a guard (C3); inputs.<name>: the host of that input's value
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
- **`$HOD_COMPONENT_DIR`** is the component's own directory, read-only, so an entrypoint can find its files.
- **`runs: container` needs `image:`,** and the image needs `sh`: Hod writes secrets and runs the entrypoint through it, as in the job container.
- **Symlinks** resolve inside the repository, the same way in `hod local run`, on the server and on a runner (`hod_pipeline::files::resolve`). A link inside the component stays a link in its copy. One pointing elsewhere in the repository, such as `common.sh -> ../../scripts/common.sh`, is followed when the job starts and its target copied in, since only the component's directory is mounted. One that leaves the repository (absolute, or `..` past the root), or points at nothing, is a compile error naming the link. The component's directory and its `component.yaml` may be links too.
- **Unknown keys are errors,** as in the pipeline file.

## 3. Pipeline syntax

```yaml
jobs:
  build:
    image: debian:12
    steps:
      - id: go
        uses: ./.hod/components/setup-go
        with:
          version_file: go.mod
      - run: go build ./...                    # PATH and GOROOT come from setup-go
        env:
          GO_VERSION: ${{ steps.go.outputs.version }}
  notify:
    needs: [build]
    steps:
      - uses: ./.hod/components/slack-notify
        with:
          channel: "#builds"
          message: ${{ "Built " + event.sha }}
        secrets: [SLACK_TOKEN]
```

- **`id:`** names a step for `steps.<id>.outputs.<name>` and `steps.<id>.result` (KIL-73) in later steps' `env:`, `with:` and `if:`. Ids are unique within a job and follow the output-name rules. `result` is `success`, `failure`, `skipped` or `cancelled`, taken before `allow_failure` (GitHub's `outcome`); a cached step is `success`. Since a failed step skips the ones after it, `failure` is only seen after `allow_failure` steps and in `post:`.
- **`uses:`** is a local path in C1 (`./` relative to the repo root, and inside the repo) and an OCI reference from C2 (`hod/setup-go@v1`, `ghcr.io/acme/deploy@v3`).
- **`with:`** values are templates, type-checked against the inputs when the pipeline compiles, CEL expressions included. They may use `steps.<id>.outputs` of earlier steps.
- **A `uses:` step takes** `id`, `name`, `with`, `env`, `dir`, `if`, `secrets`, `identity`, `timeout`, `allow_failure`, `files` and `outputs` (to re-declare a component output as the job's). It never takes `run:`, `image:` or `cache:`: caching is the manifest's to declare. Nor `push:` for now (decided 2026-11-28): push grants would go to the component's code; push from a `run:` step until a publishing component needs it.
- **Grants are checked** against `needs:`. A missing secret is a compile error naming the component and the secret. A grant the component doesn't need is allowed: the step may be a wrapper's.
- **A grant may rename** (KIL-270, decided 2026-12-07): `secrets: [{name: GHCR_TOKEN, as: OCI_PASSWORD}]` gives the step the org's `GHCR_TOKEN` as `$HOD_SECRETS/OCI_PASSWORD`, so a secret is named after what it is, not after a component, and two registries can share `oci-login` in turn: an exported file replaces the one an earlier step exported at the same path, so log in to a registry, push to it, then log in to the next. `needs:` is checked against the `as` name. `as` is allowed on any grant, job or step, as Compose's `{source, target}` is. The release, the seal, `secret_releases` and `hod local run --secret` go by the org's name.

## 4. Inputs, outputs and exports

- **Inputs:**
  - each input is set as `HOD_INPUT_<NAME>` (upper-cased; lists as JSON);
  - each is also written to `$HOD_INPUTS/<name>`;
  - all of them are written together to `$HOD_INPUTS.json`;
  - nothing is ever substituted into a script;
  - secrets never become inputs. They stay files in `$HOD_SECRETS`.
- **Input names** follow the output-name rules (letters, digits and `_`), so `HOD_INPUT_<NAME>` is always a valid shell name. GitHub keeps hyphens in `INPUT_<NAME>`, which bash can't read. Required inputs are enforced when the pipeline compiles; GitHub doesn't enforce `required`.
- **Outputs** use the existing `$HOD_OUTPUTS` contract (pipeline-format.md, section 15), declared in the manifest instead of the step. Each component step gets a `$HOD_OUTPUTS` of its own, since two components may both output `version`. Later steps read them as `steps.<id>.outputs`, and a step's `outputs:` re-declares one as the job's.
- **Exports:**
  - the component writes JSON lines to `$HOD_EXPORTS`, like `{"env":"GOROOT","value":"/opt/go"}` or `{"path":"/opt/go/bin"}`;
  - after the step, the engine checks each line against `exports:`. An undeclared name fails the step (`bad_export`), as a bad output does;
  - exports apply to every later step in the job, `post:` included;
  - PATH additions go in front of the container's own `$PATH`, read once per job, or Docker's default PATH when the image sets none (GitHub's runner loses `sh` there, actions/runner#3210). On the host they go in front of the runner's PATH. A `runs: container` component keeps its image's PATH: the directories are in the job's container;
  - only `runs: job` components export (decided 2026-12-02). A `runs: container` one passes values on as outputs, which later steps map into their `env:`.
- **Checked when the pipeline compiles:**
  - two components in one job exporting the same name;
  - the job's `env:`, or a later step's, setting a name a component exports (or `PATH` when one exports `path: true`);
  - exports of `PATH` (only `path: true` may change it), of `HOD_*`, of the built-in reserved names, of hook variables (`LD_*`, `DYLD_*`, `BASH_ENV`, `NODE_OPTIONS` and the like), or of variables that point tools at configuration or programs (`HOME`, `XDG_CONFIG_HOME`, `KUBECONFIG`, `DOCKER_CONFIG`, `CARGO_HOME`, `npm_config_*`, `GOFLAGS`, `RUSTC_WRAPPER`, `GIT_PROXY_COMMAND`, `PAGER`, `SSL_CERT_FILE` and the like);
  - `exports:` on a `runs: container` component.
- **Exports that hold a secret** (`exports: { files: [{ name: npmrc, path: ~/.npmrc, secret: NPM_TOKEN }] }`):
  - the component writes the file's content to `$HOD_EXPORT_FILES/<name>`;
  - the engine keeps it with the job's secrets (the tmpfs on Docker, the 0700 directory on the host);
  - it's placed at its path (`~` is the step's home) only before steps granted that secret, by the org's name for it whatever `as` each grant has (decided 2026-12-07), as a writable copy with mode 0600, since `docker` writes to its config. A file already there is moved aside and put back after the step;
  - it's removed after each one, whether the step passed, failed or was cancelled;
  - the step running the component must be granted the secret too;
  - masking covers the content as it covers the secret.
- **Any path under `~/` is allowed,** decided 2026-11-28. Hook variables are refused as exports, but files aren't: a credential component may need `~/.gitconfig` (`insteadOf` or a credential helper for private git dependencies), and a deny-list of files would never be complete. A file can carry code that later steps run, such as a `.bashrc`, or a `.gitconfig` with `core.sshCommand`, but only in steps granted its secret. A local component is the repository's own code anyway; for third-party components, C2's update diff and org policy flag `exports: files` paths.
- **Where a tool reads its credentials from the environment,** prefer that: `${NPM_TOKEN}` in `~/.npmrc`, `${env.X}` in Maven's `settings.xml`, `CARGO_REGISTRIES_<NAME>_TOKEN`. The config file then holds no secret, and the secret is mapped to an env var only in granted steps.

## 5. Run modes and executors

**`runs: job`:**
- **Mounting.** At job start, the engine copies each local component's directory out of the source, so a step that edits `.hod/components/` can't change what runs later. The Docker executor bind-mounts each copy read-only at `/hod/components/<step>` when it creates the job container; the IR lists them up front.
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

- **When:** a component's `post:` runs after the job's steps, **in reverse order**, if its own step started. It runs whatever happened next: success, failure, a step or job timeout, or `fail_fast`; after a run cancel, which removes the job's containers, it is skipped for now (KIL-125). A timeout's `HOD_JOB_STATUS` is `cancelled`. A step skipped by its `if:`, or never reached, has no post.
- **Timeouts and cancels stop only the running step** when the job has posts; the job's container stays until the posts are done. Posts run beyond the job's timeout, as GitHub's do (GitLab's `after_script` has to fit inside it). A second Ctrl-C in `hod local run` removes everything at once.
- **How:** in the component's run mode, with the step's grants, file exports and every export, plus `HOD_JOB_STATUS` (`success`, `failure` or `cancelled`), and a timeout of its own (5 minutes by default, `post.timeout`).
- **Result:** logged as a step of its own (`post: <name>`). A failed `post:` doesn't change the job's result unless the job had succeeded; the job then fails with `post` as the reason.
- **On a lost runner** nothing runs. The next job gets a new container anyway.

## 7. Caching

- The step cache key gets the component's content hash (C1, computed by the engine from the snapshot it runs) or digest (C2), its inputs, and the image identity it already has.
- Only components that declare `cache: { inputs: [...] }` are cached: the files those globs match are part of the key, as for a step's `cache:`. Their outputs and exports are stored with the entry, so a hit restores both. A `post:` is never cached.
- A component with secrets or identity is never cached, as today.

## 8. Lock and trust (C2)

- **The artifact:**
  - one OCI manifest with `artifactType: application/vnd.hod.component.v1`;
  - the config (`application/vnd.hod.component.config.v1+yaml`) is `component.yaml`;
  - one layer is a tar of the component's files, built the same way every time (sorted, mtime 0, modes and links kept);
  - a `runs: container` component's image is pinned by digest when it's published.
- **`hod.lock`**, at the repo root, records for each component:
  - the reference as written (`hod/setup-go@v1`);
  - the version it resolved to;
  - the digest and the repository;
  - the signer identity that was verified;
  - the image digest.

  There's no nesting, so the closure is one level deep. The compiler refuses a published component that isn't in the lock. Local components need no entry: the commit pins them.
- **`hod component update [name]`:**
  - re-resolves and shows the manifest diff, with new secrets, new network hosts, new or changed `exports: files` paths, new exported variables, a new `path: true`, a switch to `runs: job`, an input that stops being a destination and a destination whose default changes called out;
  - writes the lock;
  - `--verify` checks the lock is current, for a required check.
- **The tag-move alarm:** a locked version whose tag now points to another digest is an error, not an update.
- **A lock entry's version is its digest's:** the first time a server sees a `hod.lock` entry, it checks that the version's tag (`1.2.3` or `v1.2.3`) points at the locked digest, and remembers the answer per org, repository and version (`component_tags`); a version with no tag, or whose tag names another digest, is refused, and so is one not written as `hod component update` writes it (`1.2.3`, no `v`). Otherwise editing only the version in the lock would pass a policy block of `repository@version` or the `uses:` range. `hod local run` without a server trusts the digest, as before.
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
  - the `runs: job` allowlist. First-party `hod/*`, the org's own namespace and local paths are allowed by default; a third-party `runs: job` component needs an entry;
  - the cooldown;
  - blocked versions.
- **Fetching:**
  - the server resolves tags, verifies signatures, and caches the files part of each component by digest;
  - runners fetch it from the server with the job token, as they clone through it (ADR-0014), so registry credentials stay on the server;
  - `runs: container` images are pulled by digest with `docker pull`. Mirroring images through the server comes later.
- **The seal:** a policy can release a secret only to steps running a named, signed component (for example "`PROD_KEY` only to `hod/deploy`"). So that `LD_PRELOAD`, `NODE_OPTIONS`, `HOME` or a planted PATH directory can't turn the trusted component into arbitrary code holding the secret:
  - the component must be `runs: container`. A `runs: job` step shares the job's processes, which could read the secret, so the server refuses it;
  - the step's own `env:` and `dir:` are refused;
  - the step gets only Hod's own variables, its inputs and its grants, with its image's PATH: none of the job's `env:` or earlier exports (decided 2026-12-02). The assignment marks the secret sealed, and the engine leaves the rest out;
  - each of the component's destination inputs (`destination: true`), and every input the secret pins, must hold a value the secret pins (`--with registry=https://npm.acme.internal/`, stored in `secrets.pins`), or else, for a destination with no pin, its default. A destination with neither, and a value that reads earlier steps, are refused as `config`; another value as `secret` (decided 2026-12-03). Setting the same components again without `--with` keeps the pins; other components clear them, so pins never carry over to another component's inputs.

  The seal still fails if the component runs code from the workspace, which earlier steps could have changed: npm lifecycle scripts, a `.cargo/config.toml`, a `Makefile`. A component meant for sealed secrets should run only its own files.

## 9. Templates (C3)

```yaml
# hod.yaml
jobs:
  svc:
    uses: ./.hod/components/rust-service     # or acme/templates/rust-service@v3
    with:
      toolchain: stable
      test: [ { run: cargo test --all } ]       # a `steps` input
    needs: [lint]
    secrets: { registry: CRATES_TOKEN }       # template name: org secret

# .hod/components/rust-service/component.yaml
name: rust-service
inputs:
  toolchain: { type: string, default: stable }
  test: { type: steps, default: [] }
secrets: [registry]
jobs:
  build:
    image: 'rust:${{ inputs.toolchain }}'
    steps:
      - run: cargo build --locked
      - steps: ${{ inputs.test }}
  publish:
    needs: [build]
    if: event.tag != ""
    steps:
      - run: cargo publish
        secrets: [registry]
```

- **A template is a `component.yaml` with `jobs:`** in place of `runs:`. Its jobs take every job key except `uses:` and `with:`, since templates don't nest. It has no `on:`, `vars:` or top-level `concurrency:`.
- **Names:** each job is `<key>/<job>` (`svc/build`, `svc/publish`), even for a one-job template, so a template growing from one job to two doesn't rename its job or its status check, and so job groups ([job-groups.md](job-groups.md)) name jobs alike (changed 2026-12-02; before, a one-job template took the caller's key).
- **Short names:** inside the template, a job names its siblings by their template names, in `needs:` and in expressions (`jobs.build.outputs.version`); the compiler stores the full names. A caller's `needs:` that a template job's name would hide is an error.
  - `needs:` between a template's jobs use the template's own names.
  - The caller's `needs:` applies to every job of the template.
  - `needs: [svc]` in the pipeline waits for all of them, as with a matrix key.
  - CEL reads them as `jobs["svc/build"]`.
  - On disk the `/` becomes `.` (`path_name`); in URLs the name is percent-encoded.
- **The caller sets only `needs`, `if`, `matrix`, `with` and `secrets`.** Its `if:` is ANDed into each job's. Its `matrix:` applies to each job, and a template job with a matrix of its own is then an error.
- **Inputs are typed:** `string`, `bool`, `int`, `list(string)` and `steps`.
  - `with:` is checked in the caller's scope, with CEL included.
  - In the template, `inputs.<name>` is a CEL variable, evaluated with the job's other values, never pasted into text. A literal is folded when the pipeline compiles. Scripts get inputs through `env:`, as everywhere in Hod.
  - A site that is chosen when the run is planned (`runs-on`, `concurrency.group`) refuses an input whose value reads `jobs.*`.
- **`steps` inputs** are placed with `- steps: ${{ inputs.<name> }}` in a template's `steps:` list, and nowhere else. The caller's steps are compiled in the pipeline's file, can read earlier steps' `steps.<id>`, and can't use `inputs.*`.
- **Secrets:** the template lists the names its grants use in `secrets:`. The caller maps each one to an org secret; a name left unmapped, or a mapping the template doesn't declare, is a compile error. Inside the template, each grant keeps the template's env var name, so its scripts don't change with the caller. There's no `inherit`.
- **Every expanded job carries an origin** (`./.hod/components/rust-service`, or `acme/templates/rust-service@3.1.0` with its digest). `hod plan` notes it on each job, and `hod plan --expand` also shows the inputs and which steps came from the pipeline. Diagnostics point at the file a job or step came from.
- **Locked like step components.** A published template's steps may use published step components, which are locked in the caller's `hod.lock` with the template, as one flat closure. It can't use `./` components: those have to be published on their own.

## 10. Guards (C3)

```yaml
jobs:
  build:
    docker: true
    guards:
      - uses: hod/egress-guard@v1
        with: { mode: block, allow: [preset:npm, api.example.com] }
    steps:
      - run: npm ci && npm test
```

```yaml
# component.yaml of hod/egress-guard
runs: container
lifetime: job                 # from before the first step to after the last post:
needs: { gateway: true }      # becomes the job's route out and its DNS
inputs:
  mode: { type: string, default: audit }
  allow: { type: list(string), default: [] }
```

- **A gateway guard is the job's only way out.**
  - The job gets an `--internal` network of its own, so the job container, or the dind sidecar with `docker: true`, and the services that share its namespace can reach only the guard.
  - The guard is also on the outgoing network, with `NET_ADMIN` in **its own** namespace only, and forwards what it allows.
  - Nothing in the job can reach the guard's rules, not even a privileged container started through dind, which is why the guard isn't in the job's namespace.
- **The route contract:**
  1. The runner starts the guard and waits for `/hod/guard/ready`.
  2. It runs the guard's image once more in the job's namespace, with `NET_ADMIN` and `HOD_GUARD_PHASE=route` and `HOD_GUARD_GATEWAY=<address>`, to set the default route.
  3. It points the job's DNS at the guard: the job container's `--dns`, and dind's `dockerd --dns`.

  The job's image needs nothing for this.
- **Fails closed:**
  - On the host executor a job with a guard fails before it starts (reason code `config`).
  - If the guard exits during the job, the job has no route out, and it fails with `setup` and the guard's last log lines.
  - The run lists the guards that were active.
- **What the runner hands the guard:** its inputs as for any component, and `HOD_GUARD_HOSTS`, the `network:` lists of the job's components with their origins. An `inputs.<name>` entry is the host of that step's input value, rendered when the job starts.
- **The report:** the guard writes one JSON line per connection or lookup to `/hod/guard/report.jsonl`. After the job, the runner matches them to the steps by time; steps in a job run one at a time, and a service's traffic shows under the step it happened during. `hod local run`, `hod view` and the API show the hosts per step. In audit mode the report ends with an `allow:` list to paste.
- **Who may be a gateway:**
  - `hod/*` guards, and those named in the org's `[components] gateway` policy;
  - `hod local run` also takes local ones, for developing a guard.

  A job has at most one gateway guard, and a `lifetime: job` component can't be used as a step.
- **`hod/egress-guard`:**
  - **audit** mode resolves and allows everything, and records it.
  - **block** mode allows the union of `allow:` and `HOD_GUARD_HOSTS`:
    - DNS answers only for allowed names and refuses the rest;
    - addresses from its answers are allowed for the rest of the job;
    - on TCP 443 and 80 the TLS SNI or the `Host` header must be an allowed name, so another site on a shared CDN address isn't reachable;
    - UDP 443 is refused, so QUIC falls back to TCP;
    - everything else is rejected, so tools fail fast.
  - **Names:** `*.example.com` matches subdomains, not `example.com` itself. Presets (`preset:npm`, `preset:docker-hub`, …) are lists kept in the guard.
  - **Limits:**
    - TLS isn't intercepted, so domain fronting (an allowed SNI with another site's `Host` inside TLS) and Encrypted Client Hello get through to an allowed address;
    - IPv6 is dropped;
    - a raw IP address is reachable only if an allowed name resolved to it.

## 11. Phases

### Phase C1: The contract and local components (done 2026-11-28)
- [x] Compiler (`crates/hod-pipeline`): step `id:`, `uses:` and `with:`; a `Files` loader (`compile_with_files`: `FsFiles` for `hod`, `MapFiles` with the fetched tree for the server, `git/fetch.rs`); `component.yaml` read with its own path in diagnostics (`compile/component.rs`); `with:` typed against the inputs, defaults filled in; `needs:` checked against the grants; exports checked against each other, `env:`, and the hook-variable list (`export_problem`).
- [x] `steps.<id>.outputs` and `steps.<id>.result` (KIL-73): a step's `if:` and env are evaluated when it is reached (`StepEval`); the server releases secrets to a step whose `if:` reads earlier steps.
- [x] IR: `Step.id`, `Step.component`, `Step.with`; reason codes `bad_export` and `post`; `jobs.post_ms`.
- [x] Engine (`crates/hod-engine/src/component.rs`, `job.rs`): copies at job start, inputs three ways, per-step outputs, exports with PATH built on the container's own, secret-tied file exports, `post:` in reverse order, component cache keys.
- [x] Executors: read-only mounts at `/hod/components/<n>`, `/hod/steps`, `run_component` (`runs: container`), `base_path`, exported files, `stop_step`.
- [x] CLI: `hod component init` and `hod component test`.
- [x] Hod's own pipeline uses `.hod/components/install-squawk` (`runs: job`, PATH export); `docs/examples/components/notify` is a `runs: container` component with a secret.

What C1 left for later:
- **Posts after a run cancel** (Ctrl-C, or a cancel from the server): the first signal still removes the job's containers, so posts are skipped then (KIL-125). They run after failures, timeouts and `fail_fast`.
- **Exported files are for `runs: job` components only:** a `runs: container` component's files would go away with its container.
- **Identity for `runs: container` components:** tokens are delivered into the job's container; a `runs: container` step that is granted identity fails with a message, for now.
- **Building a local component's Dockerfile** (KIL-115).

### Phase C2: Publishing, lock and trust (built 2026-11-28)
- [x] The artifact format, and `hod component publish` (push, attach the signature): `crates/hod-oci` (references, versions, the artifact, registries through `oci-client`, key signing and verification of key and keyless bundles through `sigstore-verify`), `hod component publish --key | --no-sign`. Tested against zot (referrers API) and registry:3 (the referrers tag).
- [x] `hod.lock` (`crates/hod-pipeline/src/lock.rs`), the compiler's check against it (`compile_with_published`, IR `Component.published`), and `hod component update` (diff, tag-move alarm, cooldown, `--now --reason`, `--verify`), without a server so far: registries directly, `hod/` verified with the project key, third-party signers with `--signer`. `hod local run` fetches locked digests into `<cache>/components/`, pruned after 7 days unused. The digest pins the content, so a run doesn't re-verify the signature.
- [x] Server (built 2026-11-28):
  - registry credentials in the server config (`[[components.registries]]`);
  - a resolver on `oci-client`;
  - verification on `sigstore-verify`;
  - the per-org policy from `[components]`;
  - the artifact cache by digest and a runner endpoint;
  - the seal: a secret set with `--component hod/deploy` goes only to steps running it, and those steps can't set `env:` or `dir:` (reason code `config`); refused at assignment;
  - the CLI through the server when logged in: `POST /orgs/{org}/components/resolve` for `hod component update`, `GET /orgs/{org}/components/{digest}/files` for `hod local run`.
- [x] Runner: fetch components by digest from the server, and pull images by digest. The files come through the assignment (`JobAssignment.components`, presigned blob URLs, checked against their SHA-256), so a runner never talks to a component's registry.
- [x] `components/` in the Hod repo (components/README.md):
  - `install-release`, `setup-go`, `npm-auth`, `oci-login` and `maven-settings` (`runs: job`). The credential files are exported tied to their secret, so removing them after each granted step is oci-login's logout;
  - `slack-notify` (`runs: container`);
  - `aws-credentials` on OIDC identity (S6): web-identity env for the AWS SDKs. `vault` needs exports tied to an identity grant (KIL-131);
  - every example passes `hod component test`; the offline ones run in `just test`;
  - a `publish-components` job publishes `components/<name>` on a `<name>/v1.2.0` tag;
  - the cache presets move here later (KIL-129): they're Rust today.
- [x] Docs: the lock format ([docs/content/reference/lock.md](../docs/content/reference/lock.md), for a Renovate manager), `[components]` in [Components](../docs/content/self-hosting/components.md).

**Done when** (status 2026-11-28):
- [ ] Hod's own pipeline uses `hod/install-release` from a registry, locked by digest, in place of install-squawk and the cargo-deny and nextest scripts. This waits for publishing to ghcr.io and the real project key (KIL-130); the same path is tested end to end against zot;
- [x] a tag moved in a test registry stops `update` with the alarm;
- [x] a version under 3 days old isn't taken;
- [x] an unsigned or wrongly signed component is refused;
- [x] a runner with no registry access runs the job.

What C2 left for later:
- **Publishing the first-party set** and the real project key (KIL-130). `HOD_PROJECT_KEY` is a placeholder whose private half was thrown away.
- **`hod/vault`** (KIL-131).
- **`publish --keyless`** (KIL-126), pipeline `registries:` (KIL-127), per-platform artifacts (KIL-128), presets as components (KIL-129).
- **Credential helpers:** the CLI reads `~/.docker/config.json` `auths` only, not `credsStore` or `credHelpers`; `HOD_REGISTRY_AUTH` covers one host.

### Phase C3: Templates and the egress guard
Built in four commits after the docs (plan approved 2026-11-28):
- [x] **A. Local templates** (built 2026-11-28).
  - Compiler: `compile/template.rs`, expansion at the YAML node level before jobs compile, `<key>/<job>` names, the caller key allowlist, `inputs.*` in CEL, the `steps` input, the secrets mapping.
  - IR: `Job.template`, `Job.inputs`, `Location.file`.
  - Runtime: `inputs` bound when expressions are evaluated.
  - `hod plan --expand`.
  - What A left for later:
    - `inputs.*` in `runs-on`;
    - `hod component test` examples for templates;
    - outputs of the caller's steps, read from other jobs.
- [x] **B. Published templates** (built 2026-11-28): refs collected in two passes (the pipeline's, then its templates'), in the CLI, the server and `hod component update`; one flat closure in `hod.lock`.
- [x] **C. Guards** (built 2026-11-29; `crates/hod-executor/src/docker/gateway.rs`, `crates/hod-engine/src/guard.rs`, table `job_guard_hosts`):
  - `guards:`, `lifetime: job`, `needs: { gateway: true }` and the policy;
  - the gateway network, the route contract and dind's `--dns`;
  - failing closed on the host executor and when the guard exits;
  - the report: step times, `job_guard_hosts`, the API, `hod local run` and `hod view`.

  Tested with a test guard (alpine and an nft script).
- [x] **D. `hod/egress-guard`** (built 2026-11-29; nftables through the `nft` program in an Alpine image, since the netlink crates are GPL or link GPL libraries):
  - `crates/hod-egress-guard`: DNS, nftables, the SNI and `Host` proxy, presets, the report;
  - `components/egress-guard` and its image;
  - the done-when tests, against fixture containers, with no internet.

**Done when:**
- a repo's jobs come from a template, and `hod plan --expand` shows them with origins;
- in block mode, a job's `curl` to an unlisted host fails and an allowed one works, also from a `docker: true` container;
- audit mode lists the hosts;
- a guard on the host executor fails the job before it starts.

## 12. Not in milestone 3

- Building a local component's Dockerfile on the runner.
- `forge:` grants: forge calls through Hod's API, with a short-lived token per step.
- The `runs: wasm` spike (setup-go as a WASI component, with the allowlist enforced without containers).
- A Hod-run Fulcio, for keyless signing of components built on Hod.
- Nesting step components (capped at 3 levels if it ever comes).
- Required templates and required guards: org policy that says which jobs must come from a template or run a guard. They come with environments in milestone 4.
- Root for components (`needs: { root: true }`), only on pools that give each job its own VM.
- Mirroring images through the server.
- A Renovate manager for `hod.lock`, upstream.
- `hod component publish --keyless` (KIL-126); until then keyless signatures come from `cosign sign`.
- Pipeline `registries:` for private job, service and component images (KIL-127).
- Per-platform component artifacts in an image index (KIL-128).
- The cache presets as published data in `components/` (KIL-129).

## 13. Left for the team to settle while building

- How `hod component test` provides secrets to examples (probably `--secret`, as in `hod local run`).
- Whether `post:` gets the job's result as an input.
- The exact JSON shape of `$HOD_EXPORTS` lines, and whether `files` exports without a secret are needed.
- Whether a job behind a gateway can reach the runner host through its internal network's bridge address (to check with `com.docker.network.bridge.inhibit_ipv4` while building C).
