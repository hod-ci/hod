# Splitting the runner out of `kiln`

Research for one phase with three parts: move the runner into its own binary behind `kiln runner`, split the generated proto code along the same line, and keep CEL type checking out of the runner. Researched 2026-11-26.

**Decided and built 2026-11-26** (section 4; [ADR-0007](../adr/0007-rust.md), `crates/kiln-runner`, `crates/kiln-runner-proto`): an auto-installed runner comes from the Kiln server, over public download routes; the CLI prompts on a terminal and otherwise fails with the fix; the runner protocol gets its own crate and buf module; an installed runner doesn't update itself in this phase.

## 1. Where the code stands

- **One binary, two roles.** [ADR-0007](../adr/0007-rust.md) decided that `kiln` is both the CLI and the runner, "so one binary keeps laptops and CI on the same engine version and gives runner machines one thing to install". The split changes that ADR in place.
- **The runner is about 3,100 lines** in `crates/kiln/src/runner/`: the supervisor, the job process (`kiln runner job`, hidden, started with `current_exe()`), identity, sources, archives and the pipe. It shares only `signals.rs` (38 lines) and `tls.rs` (125 lines) with the rest of the CLI.
- **`kiln runner start` reuses `kiln login`.** `runner.rs` resolves the saved server URL and its TLS settings (`--ca-cert`, `--insecure-http`) before starting the supervisor. A separate binary has to receive those somehow.
- **`kiln runner tokens` is an API client** (REST, `runner_tokens.rs`). It stays in the CLI.
- **What the protos are.** The public API is REST (`api/openapi.json`, `kiln-api`), not protobuf. The protos describe:

  | File | Package | What it is | Who uses it | Compatibility |
  |---|---|---|---|---|
  | `pipeline.proto` | `kiln.v1` | The pipeline IR | CLI, runner, server, CEL | Stored in `runs.pipeline_ir`: field numbers never change |
  | `event.proto` | `kiln.v1` | The trigger event | CLI, server, CEL | Stored in `runs.event`: never change |
  | `runner.proto` | `kiln.v1` | The runner protocol and `RunnerService` | Server and runner, plus five step-event types the engine uses | Additive from the first release |
  | `job_process.proto` | `kiln.internal.v1` | Supervisor ↔ job process pipe | The runner only | Free: both ends are one binary |

- **The engine uses five types from `runner.proto`.** `StepStarted`, `StepFinished`, `StepOutcome`, `ServiceReady` and `ServiceExited` are used in `kiln-engine` and by `kiln run`'s console. They are job events, not protocol, and have to move before `runner.proto` can leave the CLI's build.
- **No runner-protocol message is stored.** `kiln-store` has its own Rust `RunnerInfo` and `StepStarted` types. Renaming `runner.proto`'s package changes nothing on disk.
- **CEL in the runner.** `kiln_cel::Checker` (cel-go in wasmtime) is used only by `kiln_pipeline::compile`, which runs in the CLI (`load` in `main.rs`) and in the server (`trigger.rs` and `api/secrets.rs`). The runner gets a compiled IR and only *evaluates* expressions, with `Evaluator` (cel-rust) and `Reflector` (prost-reflect). **The runner never type-checks.** wasmtime is linked in only because `kiln-cel` is one crate.
- **Dependency counts** (`cargo tree -e normal`, unique crates, the current `kiln` binary):

  | Build | Crates |
  |---|---|
  | `kiln` today | 305 |
  | without wasmtime and wasmtime-wasi | 237 (−68, including Cranelift) |
  | without connectrpc and ed25519-dalek (the runner-only parts) | 294 (−11) |
  | without both | 217 |

  So **the split barely shrinks the CLI** (`kiln run` keeps the engine, executor and checker). What it shrinks is **the runner**, by dropping the checker. Binary sizes weren't measured. That needs a release build of each.

### Corrections to what I said earlier

- The CLI does not talk to the server over the protos. It uses REST. The proto split is about separating the **runner protocol** from the **IR**, not a public API from an internal one.
- The runner does not have to match the server's version exactly. [runner-protocol.md](../design/runner-protocol.md) already says "capabilities, not version checks": from the first release, new fields are only added, and a job needing a new feature only goes to runners that advertise the matching capability. Installing the server's version is still the right default, but a mismatch is not a failure.

## 2. Prior art

### How a CLI reaches a separate binary

| Tool | Discovery | Install | Invocation | Notes |
|---|---|---|---|---|
| **Docker** | `docker-<name>` in `~/.docker/cli-plugins` and system dirs | Manual or by package (`docker-compose-plugin`) | Runs the plugin with the original arguments; every plugin must answer `docker-cli-plugin-metadata` with JSON (`SchemaVersion` "0.1.0", required `Vendor`, `Version`, `ShortDescription`) | A missing plugin is just "unknown command" |
| **Azure CLI** | Knows which extension owns each command | **Install on demand** (`extension.use_dynamic_install`, on by default since 2.12): `yes_prompt` asks "The command requires the extension X. Do you want to install it now? The command will continue to run after the extension is installed.", `yes_without_prompt` installs silently, `no` errors | In process (Python) | The closest match to the proposed UX |
| **kubectl** | `kubectl-<name>` anywhere on `PATH`; the first match on `PATH` wins; `kubectl plugin list` | Manual, or the krew index | Runs it | Hyphens map to subcommands (`kubectl-foo-bar` → `kubectl foo bar`) |
| **gh** | Installed extensions | `gh extension install owner/gh-x` downloads a release asset named `gh-x-<os>-<arch>` | Runs it | Explicit install only |
| **git, cargo** | `git-<name>`, `cargo-<name>` on `PATH` | None | Runs it | The simplest form |

### How runners and agents get the right version

| CI | Where the agent binary comes from | Version policy |
|---|---|---|
| **Concourse** | The `fly` CLI downloads itself **from the server** (`fly sync`, `/api/v1/cli?arch=…&platform=…`) | Warns on a patch difference, refuses on a minor or major one |
| **Jenkins** | `agent.jar` is served **by the controller** (`/jnlpJars/agent.jar`) | The controller takes out-of-date agents offline. The advice is to download the jar from the controller at every service start |
| **TeamCity** | Agents update themselves **from the server** after the server upgrades (or downgrades) | Running builds finish first; no new builds start until the agent matches |
| **Azure DevOps Server** | The server pushes the agent version it ships with | Each server version supports the agent deployed with it |
| **GitHub Actions** | Runners update themselves from GitHub | With `--disableupdate`, a runner more than 30 days behind the latest release stops getting jobs (enforcement paused in March 2026, resumed in June 2026) |
| **GitLab** | Installed separately | Keep the runner's major.minor in step with GitLab's; minor versions are backward compatible |
| **Woodpecker** | Installed separately | The agent checks the server's gRPC protocol version and refuses to connect on a mismatch (3.17) |
| **Buildkite** | Installed separately, release channels | Backward compatible within a major version |

Two patterns stand out:
1. **Self-hosted CI servers serve their own agent** (Jenkins, TeamCity, Azure DevOps Server, and Concourse for its CLI). The server always holds the matching build, it works air-gapped, and nothing needs credentials for a release host.
2. **Version matching is enforced with protocol versions or capabilities, not exact versions** (Woodpecker's protocol check, GitLab's major.minor, Kiln's capabilities). Kiln already has the second pattern.

### Verifying a download

- **SHA-256 over HTTPS** is what `install.sh` does today. It protects against corruption, not against a compromised release host.
- **minisign**: one pinned public key, verifies offline, small Rust crate (`minisign-verify`). cargo-binstall chose it first because it "has zero options to choose from".
- **cosign / Sigstore** keyless signing: no key to manage, but verification needs the transparency log online.
- A common middle ground is signing the `SHA256SUMS` file and checking each archive against it.
- If the server serves the runner, the trust root is the server's TLS connection, which is the same trust a runner already gives the server for its jobs. Signing then matters for the GitHub-release path only.

## 3. Findings per part

### 3.1 The runner binary and the `kiln runner` forwarding command

- **The CLI keeps `kiln runner start` as a real clap subcommand** that forwards its arguments (`trailing_var_arg` plus `allow_hyphen_values`). Then `--help`, completion and the install prompt work before the runner exists, which Docker's "unknown command" doesn't do.
- **The CLI passes what it resolved**: the server URL and its TLS settings from `kiln login`, as flags or environment variables. Then `kiln-runner` doesn't need to read the CLI's config.
- **Hand over with `exec`** (`std::os::unix::process::CommandExt::exec`), so the runner owns signals and graceful shutdown, and systemd or Docker see one process. Runners ship for Linux only today. Windows has no `exec` and would need a child process that forwards Ctrl-C.
- **Lookup order**: `kiln-runner` on `PATH`, then the CLI's install directory (`$XDG_DATA_HOME/kiln/runner/<version>/kiln-runner`). Production images and packages ship `kiln-runner` directly and never download anything.
- **The install prompt only appears on a TTY** (the CLI plan says no command prompts when piped). Otherwise the command fails with the fix: `kiln runner install`, or `--yes` / an environment variable, following Azure's `yes_without_prompt`.
- **Which version**: the server's (`ServerInfo.version`). If the server is unreachable, the CLI's own version, with a warning.
- **The job process** becomes `kiln-runner job`, still started with `current_exe()`.
- **Packaging changes**: `.kiln/dist.sh` builds and archives both binaries, `install.sh` stays CLI-only, the `Dockerfile` copies `kiln-runner`, the runner service in `compose.yaml` runs `kiln-runner start`, and the docs that say `kiln runner start` keep working as written.

### 3.2 Splitting the proto code

- **Move the five step-event types** from `runner.proto` into a shared IR file in `kiln.v1` (built as `proto/kiln/v1/step.proto`). Their full names stay `kiln.v1.StepStarted` and so on, so the CEL declarations and the engine don't change.
- **Give the runner protocol its own package**, `kiln.runner.v1`, and put the job-process protocol next to it (`kiln.runner.internal.v1` or in the same package). Neither is stored, and both are still pre-release and change freely (memory: no `reserved` before release).
- **buffa can generate across crates**: `protoc-gen-buffa` takes `extern_path=.kiln.v1=::kiln_proto::kiln::v1`, and connect-rust's codegen requires every message type to resolve through buffa's extern paths. A `kiln-runner-proto` crate can therefore refer to `kiln_proto`'s IR types without generating them twice. One limit: lazy views of extern types stay eager.
- **buf v2 can hold one module per directory**, each with its own `breaking` rules. That would let buf enforce what is now only written in docs: the IR is never broken, the runner protocol is additive after the release, the job process is free.
- **A lighter alternative** is one crate with the runner package behind a cargo feature. The compile savings are the same, but there's no separate buf module and no crate boundary. With the runner moving to its own crate, the separate crate is the cleaner fit.
- **`descriptors.binpb`** (for CEL and reflection) only needs the IR packages, so it gets smaller too.

### 3.3 CEL in the runner

- Split `kiln-cel`'s checker behind a cargo feature (for example `check`, on by default), and the same for `kiln_pipeline::compile`. `kiln-runner` depends on both without the feature, and the CLI and server keep it.
- This takes wasmtime, wasmtime-wasi and Cranelift out of the runner: 68 of its 305 crates, including the slowest to build. `kiln-cel`'s `build.rs` also stops needing Go or `KILN_CELCHECK_WASM` for runner builds.
- Cargo's feature unification is per build: `cargo build -p kiln-runner` alone gets the runner without the checker, but a workspace build with the CLI turns it on everywhere. Release builds use `-p`, and a CI check (`cargo tree -p kiln-runner -i wasmtime` must find nothing) keeps it that way.
- **Out of scope, worth an issue**: wasmtime can run precompiled `.cwasm` modules with only the `runtime` feature, without Cranelift. Compiling celcheck at build time would remove Cranelift from the CLI and server binaries too. Costs: `Module::deserialize` is `unsafe` (only for bytes we built), the artifact is tied to one wasmtime version and target, and the build gains a compile step per target.

## 4. Choices for the user

1. **Where an auto-installed runner comes from.**
   - *From the Kiln server* (Jenkins, TeamCity, Azure DevOps Server, Concourse): always the matching version, works air-gapped, needs no GitHub credentials (the repository is private, so `install.sh` needs `gh` or a token today). Cost: the server image carries the runner for each architecture, and the server gains a download endpoint.
   - *From GitHub releases* (gh extensions, Docker plugins by package): nothing new on the server, but it needs GitHub access, and air-gapped sites install by hand.
   - Recommendation: from the server, with GitHub releases and packages as the manual path.
2. **The prompt default.** Azure prompts by default and offers a silent mode for scripts. Recommendation: the same, prompting on a TTY and failing with the fix elsewhere.
3. **The proto shape.** A separate `kiln-runner-proto` crate and buf module (recommended), or one crate with a feature.
4. **Updating an installed runner.** TeamCity and GitHub update themselves, GitLab and Buildkite leave it to the operator. Recommendation: not in this phase. `kiln runner start` installs the server's version next to an older one and uses it. A running runner never replaces itself, which goes in Linear as a follow-up.

## Sources

- [Docker CLI plugin metadata](https://pkg.go.dev/github.com/docker/cli/cli-plugins/metadata), [manager](https://pkg.go.dev/github.com/docker/cli/cli-plugins/manager)
- [Azure CLI extensions](https://learn.microsoft.com/cli/azure/azure-cli-extensions-overview), [dynamic install announcement](https://techcommunity.microsoft.com/t5/azure-tools/azure-cli-az-config-and-the-new-dynamic-extension-installer-are/ba-p/1611913)
- [kubectl plugins](https://kubernetes.io/docs/tasks/extend-kubectl/kubectl-plugins/), [creating GitHub CLI extensions](https://docs.github.com/en/github-cli/github-cli/creating-github-cli-extensions)
- [Concourse `fly sync` source](https://grok.dragonflybsd.org/xref/dports/net/concourse-fly/concourse-6.7.1/fly/commands/sync.go), [fly version mismatch (Stack Overflow)](https://kiwix.lema.org/stackoverflow.com_en_all_2023-11/questions/39881547/can-fly-cli-tool-be-used-for-any-concourse-machine)
- [CloudBees: agent.jar from the controller](https://docs.cloudbees.com/d/kb-115001416548), [updating agent.jar on Windows](https://community.jenkins.io/t/solved-how-to-update-agent-jar-on-windows-agent/5456)
- [TeamCity: upgrading server and agents](https://www.jetbrains.com/help/teamcity/upgrading-teamcity-server-and-agents.html)
- [Azure DevOps Server agent updates](https://devblogs.microsoft.com/devops/azure-devops-server-2020-1-2-2020-0-2-and-2019-1-2-releases/), [v4 agent](https://learn.microsoft.com/azure/devops/pipelines/agents/v4-agent)
- [GitHub: disabling runner updates](https://github.blog/changelog/2022-02-01-github-actions-self-hosted-runners-can-now-disable-automatic-updates), [enforcement paused](https://github.blog/changelog/2026-03-13-self-hosted-runner-minimum-version-enforcement-paused/), [enforcement timeline](https://github.blog/changelog/2026-06-12-github-actions-minimum-version-enforcement-timeline-for-self-hosted-runners/)
- [GitLab Runner](https://docs.gitlab.com/runner/), [endoflife.date](https://endoflife.date/gitlab-runner)
- [Woodpecker releases](https://github.com/woodpecker-ci/woodpecker/releases), [server gRPC package](https://pkg.go.dev/go.woodpecker-ci.org/woodpecker/server/grpc)
- [Buildkite agent v3 to v4](https://buildkite.com/docs/agent/v3-v4-upgrade-guide)
- [cargo-binstall SIGNING.md](https://www.github.com/cargo-bins/cargo-binstall/blob/main/SIGNING.md), [verifying with cosign](https://edu.chainguard.dev/open-source/sigstore/cosign/how-to-verify-file-signatures-with-cosign/)
- [buf.yaml v2](https://buf.build/docs/configuration/v2/buf-yaml/), [modules and workspaces](https://buf.build/docs/cli/modules-workspaces/), [breaking rules](https://buf.build/docs/breaking/rules/)
- [Wasmtime: pre-compiling](https://docs.wasmtime.dev/examples-pre-compiling-wasm.html), [minimal embedding](https://docs.wasmtime.dev/examples-minimal.html)
- Local sources: `protoc-gen-buffa` 0.9.2 (`extern_path` option), `connectrpc-codegen` 0.9.0 (`extern_paths`)
