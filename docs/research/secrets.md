# Secrets in CI: prior art, incidents, and what Kiln takes from them

Research for milestone 3. Started 2026-11-23 with `act`, and widened on 2026-11-25 to a dozen CI systems and tools and eight incidents. Revised the same day after questions on per-step versus per-job grants and on what runs alongside a step. **Decided 2026-11-25** (the open choices at the end) and **built** as phases S1 to S6 of [docs/design/secrets.md](../design/secrets.md), 2026-11-25 to 2026-11-27, with OIDC in [oidc.md](oidc.md) and [ADR-0019](../adr/0019-oidc-issuer.md). Kiln's current design is in [pipeline-format.md](../design/pipeline-format.md) (section 7, components), ARCHITECTURE.md (Caching, Logs, Security model) and [ADR-0013](../adr/0013-runner-identity-and-job-tokens.md).

Claims are from vendor docs unless marked. Where only a secondary source or a partial read backs a claim, it says so.

## Kiln today

- **No secrets yet.** The compiler reserves `secrets:` on jobs and steps as a future key and refuses it. execution.md lists secrets under "Not yet".
- **Kiln's own credentials stay out of sight.**
  - The job token (`kjob_`) is held by the runner's supervisor; the job process never sees it (ADR-0013).
  - The checkout gets its token in an environment variable, never in a URL or `.git/config`.
  - A `push:` step's token goes in with `docker exec --env NAME`, the value held only in the CLI's environment, so `ps` on the host doesn't show it.
- **Tokens are opaque, hashed and prefixed** (`kreg_`, `kacc_`, `kjob_`, `kpush_`), so secret scanners can recognise a leaked one.
- **The design so far:**
  - secrets are granted per step (`secrets: [NAME]`), and the compiler checks components' declared `needs:` against the grants;
  - local runs read secrets from a file or a prompt, "never from production by default";
  - on a server: OIDC federation first, then static secrets with envelope encryption, injected only into the jobs that declare them;
  - logs are masked on the runner before they are sent, and the `LogChunk` comment promises "secrets already masked";
  - fork pull requests get no secrets; steps that read secrets aren't cached by default, and secrets never go into a cache key;
  - components declare `network:` (an egress allowlist) as well as `secrets:`.

### How Kiln runs steps, and why that matters here

The Docker executor starts **one container per job** and runs each step in it with `docker exec` (execution.md, section 3). A step's background processes keep running after the step ends. Three things follow:

1. **A per-step grant isn't a security boundary inside one container.** Code that ran in an earlier step can get at a later granted step in three ways:
   - **A leftover process** (an `npm install` postinstall daemon, `server &`) runs as the same user. It can read the granted step's environment from `/proc/<pid>/environ`, or the secret file while it exists. tj-actions and Shai-Hulud read the runner's memory in the same way (see Incidents).
   - **A replaced tool.** The container usually runs as root, so earlier code can replace `npm`, `git` or `curl` on the `PATH`, and the granted step runs the replacement.
   - **A poisoned workspace.** `npm publish` runs lifecycle scripts and `cargo publish` runs `build.rs`, so a granted step that builds or publishes runs whatever earlier steps left in the workspace.
2. **A grant still protects against the common attack.** Most attacks are opportunistic: Codecov, Shai-Hulud and most npm malware grab the environment and readable files the moment they run, during an install, send them out, and leave. A secret granted only to the publish step isn't there to grab. A grant also keeps a secret out of logs and tools that print the environment, and out of `docker inspect`. It doesn't stop a targeted attack by code that ran earlier in the same job.
3. **The job is the real boundary.** A job is a fresh container that gets only the `files:` it declares from the jobs it needs. To keep a secret away from code you don't trust, put the step that uses it in its own job. PyPI's trusted-publishing guide and GitHub's hardening guide recommend this: build without secrets, then publish in a second job. Security-minded projects do it. Most teams won't, because it's slower and Docker images are awkward to pass between jobs.
4. **Kiln's runner is better placed than GitHub's.** On GitHub, the runner worker process holds every secret the job may use, and the job can read its memory with `sudo`. In Kiln the supervisor sits outside the container. A job container only ever holds what was granted to its steps.

### What runs at the same time as a granted step

Steps in a job run one after another; parallelism in Kiln is jobs and matrix instances (execution.md, section 1). But a granted step isn't alone:

| Runs alongside | Exposure | What to do |
|---|---|---|
| Other jobs and matrix instances (Docker executor) | None: each is its own container with its own grants | Audit each release per job: one secret can go to N instances at once |
| Background processes from earlier steps | The `/proc` and secret-file reads above | Mask the job's **whole** output stream, not only the granted step's; warn when processes are still running before a granted step |
| Services | None: separate containers, sharing only the network | Grant secrets to services explicitly; registry credentials for private images are used by the runner and never enter a container |
| Other jobs on the same **host executor** runner | Same OS user: `/proc` and each other's directories | See below |

**Leftover-process warning.** Before a step that has secrets, the runner can list the container's processes (`docker top`) and log, for example, `2 processes from step "install" are still running while "publish" has NPM_TOKEN`. It's cheap and keeps the `server &` pattern working, and turns a silent risk into a visible one. None of the systems in this research does it. A pipeline could opt in to stopping those processes first.

**Masking the whole stream.** If only the granted step's output is masked, a leftover process that prints the value while the step runs, or after it, leaks it. Masking applies to every line of the job and its services' logs, from the moment a secret is released until the job ends.

**Host executor.** On a host runner, parallel jobs run as the same OS user, so one could read the secrets of another running at the same time. Buildkite has the same problem: an agent with `spawn: N` runs several jobs on one machine as one user, and isolation comes only from the Docker plugin or one job per VM. Options: run host jobs one at a time when any has a secret, a separate OS user per job slot, or document that a host runner is one trust domain.

**If parallel steps are ever added, don't run them in one container.** Two steps running at once in one container share every secret either was granted, so per-step grants would mean nothing between them. Woodpecker runs parallel steps as separate containers. Jenkins `parallel` branches share the agent, so its credential scoping is binding only. GitHub and GitLab have no parallel steps. Buildkite's parallel "steps" are jobs, each on its own agent, which is Kiln's model: Kiln's jobs are Buildkite's steps.

## Prior art

### GitHub Actions

Sources: [using secrets](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-secrets), [workflow commands](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands), [`pull_request_target`](https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target), [REST: secrets](https://docs.github.com/en/rest/actions/secrets), [2026 security roadmap](https://github.blog/news-insights/product-news/whats-coming-to-our-github-actions-2026-security-roadmap/).

- **Scopes:** organization (to all, private, or selected repositories), repository, and environment. Environment secrets are released only to jobs that name the environment, after its rules pass: required reviewers, branch rules, a wait timer.
- **Every step in a job can read every secret** through `${{ secrets.X }}`. A secret reaches a process only when mapped into `env:` or `with:`, but the runner holds all of them for the job.
- **Forks:** `pull_request` runs from forks get no secrets and a read-only `GITHUB_TOKEN`. `pull_request_target` runs the base branch's workflow *with* secrets. Checking out and building the PR's code there is the "pwn request" pattern behind many incidents. Since November 2025, environment rules for `pull_request_target` are checked against the default branch ([changelog](https://github.blog/changelog/2025-11-07-actions-pull_request_target-and-environment-branch-protections-changes/)).
- **Clients encrypt secrets before upload.** The API hands out a per-repository public key (`key_id` and `key`). Clients encrypt the value with a libsodium sealed box and send only the ciphertext.
- **Masking:** exact values, plus anything registered with `::add-mask::`. The docs say not to store structured data (JSON, encoded blobs) as a secret, because masking it is unreliable; store each field as its own secret. A masked value can't be set as a step output. Values transformed, generated or split before printing aren't masked.
- **The 2026 roadmap** (March 2026; dates are relative, and shipped status wasn't checked):
  - **Scoped secrets:** a secret is bound to repositories, branches or environments, workflow paths, or trusted reusable workflows. "Secrets are no longer implicitly inherited." "Modified or unexpected workflows won't receive credentials." Preview 3–6 months, GA 6 months.
  - **Write access no longer manages secrets.** That moves to a dedicated role.
  - **A native egress firewall** that runs outside the runner VM at layer 7, so it "remains immutable even if an attacker gains root access". It has a monitor mode, then enforcement against an allowlist of domains, IP ranges and HTTP methods.
  - **Dependency locking:** a `dependencies:` lock of every action by SHA, like `go.sum`.
- **Secret scanning of workflow logs** (public preview, [2026-11-09](https://github.blog/changelog/2026-11-09-secret-scanning-detects-secrets-in-github-actions-workflow-logs/)). GitHub scans logs after a run for known provider patterns, and the alerts outlive the logs. It is Enterprise Cloud only, and doesn't scan generic secrets or values already masked.

### GitLab CI

Sources: [CI/CD variables](https://docs.gitlab.com/ci/variables), [ID tokens](https://docs.gitlab.com/ci/secrets/id_token_authentication), [Vault](https://docs.gitlab.com/ci/secrets/hashicorp_vault).

- **Variables carry flags rather than being a separate kind:**
  - *protected*: only for pipelines on protected branches and tags;
  - *masked*, or *masked and hidden* (GitLab 17.4): hidden values can't be read back in the UI;
  - *environment scope*: a variable for `production` only.
- **Masking has strict rules:** at least 8 characters, a single line, and only the base64 alphabet plus a few symbols (`@ : . ~`); values that don't fit can't be masked. Users complain that many real tokens fall outside these rules ([issue 250744](https://gitlab.com/gitlab-org/gitlab/-/issues/250744)). According to one docs mirror, the default visibility became *Masked* in GitLab 18.3 (unconfirmed).
- **File-type variables:** the runner writes the value to a temporary file and sets the variable to its path. A type can be set only in the UI or API, not in `.gitlab-ci.yml`.
- **The docs are honest about the limits:** malicious code in `.gitlab-ci.yml` can send variables to a third party "regardless of the masked setting", and protected variables leak if malicious code reaches a protected branch.
- **External secrets:** `id_tokens:` mints a JWT per job, with an `aud` the job names. `secrets:` uses it to fetch from Vault, GCP Secret Manager or Azure Key Vault when the job starts. Fetched secrets are **files by default** (`file: false` opts out). The older `CI_JOB_JWT` was deprecated, because one token with a fixed audience could be replayed to any service.

### Buildkite

Sources: [Buildkite secrets](https://buildkite.com/docs/pipelines/security/secrets/buildkite-secrets), [access policies](https://buildkite.com/docs/pipelines/security/secrets/buildkite-secrets/access-policies), [redactor](https://buildkite.com/docs/agent/v3/cli-redactor), [risk considerations](https://buildkite.com/docs/pipelines/security/secrets/risk-considerations), [OIDC](https://buildkite.com/docs/pipelines/security/oidc).

- **Two models:**
  - **Agent hooks** (the original): secrets live on the agents' machines or in a bucket, and an `environment` hook exports them. They are scoped by which agents (queues) can run the job.
  - **Buildkite Secrets** (hosted): cluster secrets. A job fetches one with `buildkite-agent secret get` through the agent's job API, or lists them under a `secrets:` key in pipeline YAML (agent 3.106 or later).
- **Access policies** are rules over claims: `pipeline_slug`, `build_branch`, `cluster_queue_key`, and others. A rule matches when all its claims match, and a secret is released when any rule matches. Only cluster maintainers and org admins can edit policies. In October 2026, pipeline-scoped secrets and conditions on build source and creator were added ([InfoQ](https://infoq.com/news/2026/10/buildkite-ci-secrets-agentic), read only in part).
- **Redaction:**
  - values from `secret get` are redacted automatically;
  - environment variables are redacted when their *name* matches `BUILDKITE_REDACTED_VARS`, which defaults to patterns like `*_PASSWORD`, `*_SECRET`, `*_TOKEN`, `*_KEY`;
  - values under 6 bytes aren't redacted, and the agent warns about each. A broad pattern like `*KEY*` filled logs with these warnings ([agent issue](https://redirect.github.com/buildkite/agent/issues/2660)).
- **Interpolated secrets are refused at upload.** By default the agent refuses a pipeline upload that contains a secret's value, so that secrets interpolated into the YAML aren't stored in the build's definition ([agent PR 1593](https://redirect.github.com/buildkite/agent/pull/1593)).
- **OIDC tokens are redacted too.** `buildkite-agent oidc request-token` needs the job API socket, so the minted token can be added to the redactor (agent 3.104).

### CircleCI

- **Contexts** are org-level sets of variables. **Security groups** restrict who can run jobs that use a context, and expression restrictions limit contexts to branches or other run values.
- **The 2023 breach** ([incident report](https://circleci.com/blog/jan-4-2023-incident-report)): malware on an engineer's laptop stole a 2FA-backed SSO session. The attacker reached production and took customers' environment variables, keys and tokens, together with the encryption keys needed to decrypt them. Every customer was told to rotate every secret stored in CircleCI. Encryption at rest helped little, because the keys sat in the same reach as the data.

### Jenkins

- The **Credentials** plugin stores typed credentials: username and password, secret text, secret file, SSH key, certificate. They are scoped to the whole instance or to a folder. `withCredentials` binds them for one block, and the output is masked while the block runs.
- **Groovy string interpolation** is the classic leak. `sh "curl -u $TOKEN"` puts the value into the command, where it is recorded and can be mangled. Jenkins now warns about it, and the advice is single quotes, so the shell expands the variable ([CloudBees](https://docs.cloudbees.com/docs/cloudbees-ci/latest/automating-with-jenkinsfile/string-interpolation)). The check has false positives ([JENKINS-64631](https://issues.jenkins.io/browse/JENKINS-64631)).

### Azure Pipelines

- **Secret variables aren't put into the environment.** A step must map each one with `env:`, so a dependency that dumps the environment finds nothing it wasn't given ([docs](https://learn.microsoft.com/azure/devops/pipelines/process/set-secret-variables)).
- Masking is exact-value only. Substrings of a secret aren't masked.
- Variable groups can be linked to Azure Key Vault, which fetches the values when the run starts.

### Woodpecker

Sources: [secrets](https://woodpecker-ci.org/docs/usage/secrets), [encryption](https://woodpecker-ci.org/docs/1.0/administration/encryption).

- **Secrets can be limited to plugins**, which run a fixed image with settings rather than arbitrary commands. They can also be limited to named images (and tags), and to events. Pull request events get no secrets by default. The plugin docs warn that a plugin "is not secure on its own": the guarantee is only that pipeline code can't run commands inside it.
- **Encryption at rest is off by default.** A plain key gives AES with no rotation. A Google Tink keyset gives AEAD with key rotation, and once a key is set, the server refuses to start without it.

### Concourse

- **Credential managers** (Vault, CredHub, AWS Secrets Manager, Kubernetes) are read when a step needs a value, not copied into Concourse's database. A missing value fails the step. Optional caching follows the Vault lease.
- **`var_sources`** let a pipeline name several managers.

### Dagger

Sources: [secrets](https://docs.dagger.io/api/secrets), [providers](https://docs.dagger.io/features/secrets), [0.5 release](https://dagger.io/blog/dagger-0-5-0).

- **A secret is a type.** It can't be passed where a string is expected, so it can't end up in a log, an image layer or a cache key by accident.
- **Scrubbing** covers all output streams, and since 0.5 also multi-line values such as SSH keys and certificates.
- **Secrets never go into the cache.** An operation that uses one doesn't include the value in its cache key.
- **Providers by URI:** `env://NAME`, `file://path`, `cmd://"gh auth token"`, `op://vault/item/field` (1Password), `vault://`, `gcp://`, `aws://`, `libsecret://` (GNOME Keyring). This is the closest prior art for `kiln run`: the user says where each secret comes from, and nothing is read that wasn't named.

### BuildKit, act, 1Password

- **BuildKit** `RUN --mount=type=secret,id=x` mounts the secret as a file under `/run/secrets/` for that one instruction, or into an env variable with `env=`. It never enters a layer, unless the build copies it out ([Docker docs](https://docs.docker.com/build/building/secrets/)).
- **1Password `op run`** resolves `op://` references into environment variables and masks the values in the child's output. The masking pipes the output, so tools lose their TTY, colours and line buffering ([forum](https://www.1password.community/discussions/developers/68-op-run-no-color-output/138369)).
- **act**, from the first version of this research (sources: [usage guide](https://nektosact.com/usage/index.html); `cmd/root.go` and `pkg/runner/logger.go`, master, read 2026-11-23):
  - **Secrets come in three ways:** `-s NAME=value` (lands in shell history), `-s NAME` (read from the environment or prompted for; the recommended way), and `--secret-file`. The secret file defaults to `.secrets`, so a file with that name in the working directory is loaded without being asked for.
  - **`GITHUB_TOKEN` defaults to the user's `gh auth token`.** On GitHub, this token lasts one job and reaches one repository. Under act it is the user's personal token, available to every action in the workflow, third-party ones included.
  - **No per-step grants,** case-insensitive names, and a missing secret is likely an empty string. Values reach containers as environment variables, so `docker inspect` shows them, and `--reuse` keeps the containers after the run.
  - **Masking is per log message and exact values only.** Encoded forms aren't masked. Multi-line values likely leak, because output is logged line by line. That is inferred from the code, but the same bug was real in [Vault's GitHub Action](https://github.com/advisories/GHSA-4mgv-m5cm-f9h7) and in Gitea's runner, fixed in 2026. Debug output isn't masked, and `--insecure-secrets` turns masking off.

## Incidents

| Year | Incident | How the secrets got out | What it says to Kiln |
|---|---|---|---|
| 2021 | [Codecov bash uploader](https://about.codecov.io/apr-2021-post-mortem/) | A tampered script, run in CI for two months, sent every environment variable to the attacker | Code that runs in a job reads its whole environment. Give it only what was granted. |
| 2021 | [Travis CI, CVE-2021-41077](https://nvd.nist.gov/vuln/detail/CVE-2021-41077) | For a week, a bug gave forks' PR builds the upstream's secrets | "No secrets for forks" is one server check. Test it, and fail closed. |
| 2023 | [CircleCI](https://circleci.com/blog/jan-4-2023-incident-report) | A stolen employee session reached production; the secrets and their keys were taken | Keep the encryption key out of the database's reach (KMS), and make rotating everything possible. |
| 2024 | [Ultralytics](https://blog.pypi.org/posts/2024-12-11-ultralytics-attack-analysis/) | A `pull_request_target` injection poisoned the Actions cache. Release builds then took the poisoned cache, and a leftover PyPI token was used later. | Untrusted runs never write a cache that trusted runs read (Kiln's scopes already do this). Prefer short-lived identity to stored tokens. |
| 2025 | [tj-actions/changed-files](https://unit42.paloaltonetworks.com/github-actions-supply-chain-attack/) | A compromised action read `Runner.Worker`'s memory and printed the secrets base64-encoded twice, past masking, into public logs. 23,000 repos used it. | Masking can't stop code that wants to leak. The fix is not having the secret there: per-step grants, separate containers. Pin components by digest (`kiln.lock` does). |
| 2025 | [GhostAction](https://blog.gitguardian.com/ghostaction-campaign-3-325-secrets-stolen/) | Hijacked accounts pushed workflows that posted secrets to a webhook: 3,325 secrets from 817 repos. A 2026 wave was mostly held by GitHub's approval for first-time workflows. | A pipeline change on a branch shouldn't unlock production secrets. Bind secrets to branches and events. |
| 2025–26 | [Shai-Hulud](https://blog.gitguardian.com/shai-hulud-2/) and Mini Shai-Hulud | An npm worm. Installed packages ran TruffleHog, read runner memory, and swapped CI tokens for npm publish rights, then published themselves again. | Dependency installs are the usual attacker. The secrets a publish step needs shouldn't be in the container where `npm install` ran. |
| 2025 | [PromptPwnd](https://aikido.dev/blog/promptpwnd-github-actions-ai-agents) | AI agents in CI (Gemini CLI, Claude Code, Codex) read issue and PR text that told them to print secrets | Kiln's AI triage must never see a secret's value, and agents in jobs get grants like any step. |

Two patterns run through all of these:
- **Masking is a guard against accidents, not against attackers.** Every attack above ran code in the job and simply encoded or sent the value elsewhere.
- **What works is less exposure:** fewer secrets in fewer places for less time (grants, OIDC), egress limits, and binding secrets to trusted refs.

What would have stopped each one is mostly not separating steps:

| Attack | What stops it |
|---|---|
| GhostAction: a pushed workflow steals secrets | Secrets released only to protected refs or events, so a change on a branch gets nothing |
| Travis, pwn requests | No secrets for forks, enforced and tested on the server |
| Codecov, Shai-Hulud, npm malware | Per-step grants (nothing present during installs), and short-lived scoped credentials (OIDC), so what's stolen expires |
| tj-actions | Pinning by digest (`kiln.lock`), and per-step grants |
| CircleCI | Keys in a cloud key service, write-only values, rotating everything |
| Code that sends data anywhere | Egress limits (later, with microVMs) |

## Across systems

### Scope: who can get a secret

| | GitHub | GitLab | Buildkite | CircleCI | Woodpecker | Kiln today (design) |
|---|---|---|---|---|---|---|
| Stored at | org, repo, environment | instance, group, project | cluster (and pipeline, 2026) | org (contexts), project | org, repo | org (ADR-0011) |
| Released by | environment rules; scoped secrets (roadmap) | protected refs, environment scope | policy claims: pipeline, branch, queue | security groups, expressions | events, images, plugins only | — |
| Within a job | every step | every script line | every step (hooks) or what's fetched | every step | every step, or plugin steps only | **per step** |
| Fork PRs | none | run in the fork's project | off by default | off by default | none | none |

No system scopes secrets per step except through a separate container: Woodpecker's plugin-only secrets, BuildKit's per-`RUN` mounts, and Dagger's per-operation secrets. GitHub's 2026 roadmap scopes by workflow path, not by step.

### Per step or per job

| System | Granted to | What a step is | Real isolation between steps? |
|---|---|---|---|
| GitHub Actions | the whole job (environments are per job); each step maps what it uses into `env:` | processes on one VM | No. The runner holds all the job's secrets, and tj-actions read them from its memory |
| GitLab CI | the job (variables, `secrets:`) | lines of one shell script | No |
| CircleCI | the job (contexts) | processes in one container | No |
| Azure Pipelines | each step, mapped with `env:` (never automatic) | processes on one agent | No. The mapping keeps a secret out of other steps' environments, but nothing isolates it |
| Jenkins | a `withCredentials { }` block | the same agent and workspace | No; the block scopes the binding and the masking |
| Buildkite | each step, but a step **is** a job, on its own agent | separate jobs | Yes, because the job is the step |
| Woodpecker, Drone | each step, optionally plugin steps only | a container per step, sharing a workspace volume | Yes; plugins can't run arbitrary commands either |
| Tekton | each step (env or volume per container) | a container per step, in one pod | Mostly: shared network and volumes, not processes by default |
| Dagger, BuildKit | each operation (`withExec`, `RUN --mount=type=secret`) | a container per operation | Yes |

Systems either give secrets to the whole job, or get real per-step grants from a container per step. GitHub, Azure and Jenkins sit in between: per-step mapping in one shared environment. That keeps secrets out of logs and out of steps that don't use them, but doesn't stop malicious code. Kiln's planned per-step grants are in this middle group.

### What secrets are used for

| Use | Example | Where the secret must be |
|---|---|---|
| Installing private dependencies | an npm token for private packages, Maven settings, a private pip index, a private image | in the install step itself, the step that runs untrusted dependency code |
| Tests against real services | e2e API keys, a staging database | in the test step, which runs project and dependency code |
| Publishing | `npm publish`, `cargo publish`, `docker push` | in a step whose tool often runs project code |
| Deploying | `terraform apply`, `kubectl`, a cloud CLI | in a step that runs providers or plugins it downloaded |
| Notifying, uploading | Slack, a coverage upload | in a small step that runs fixed code |

No isolation scheme can protect the first two rows: the untrusted code needs the secret to work. What protects them is scoped, read-only, short-lived tokens, and not releasing the secret to runs that shouldn't have it. Isolating a step in its own container helps only the last row, and publishing when the tool runs no project code.

### Delivery: environment variable or file

- **Environment variables** are what tools expect. But child processes inherit them, a process can read them from `/proc/<pid>/environ`, and `docker inspect` shows any variable set when the container was created. Azure Pipelines doesn't map them unless asked to; GitHub maps them only through `env:`.
- **Files** (GitLab file variables and its external secrets, BuildKit, Kubernetes, `docker secret`) stay out of the environment and out of `docker inspect`. They hold multi-line values naturally, and can be removed when the step ends. GitLab and BuildKit default to files for fetched secrets.

### Masking

| | Match on | Encodings | Multi-line | Short values | Opt-out |
|---|---|---|---|---|---|
| GitHub | exact value, `add-mask` | no | per line | masked anyway | — |
| GitLab | exact value | no | refused (single line only) | refused (< 8 chars) | — |
| Buildkite | exact value of named vars, `secret get` | no | yes | not masked (< 6 bytes), warns | `--skip-redaction` |
| Azure | exact value | no | — | masked; substrings not | — |
| Dagger | exact value | no | yes (0.5+) | — | — |
| act | exact value | no | likely leaks | masked anyway | `--insecure-secrets` |

No system masks encoded forms by default. Every system documents masking as best effort.

### Storage on the server

- **GitHub** encrypts on the client (a sealed box to the repository's key). A value never travels in clear text through the API, and can't be read back.
- **GitLab** encrypts with the instance's `db_key_base`, and rotating that key is a project on its own ([GitLab design doc](https://handbook.gitlab.com/handbook/engineering/architecture/design-documents/encryption_keys_rotation/)).
- **Woodpecker** encrypts with AES (no rotation) or Tink (rotation). It is off by default.
- **CircleCI's breach** shows the failure mode: once the keys sit next to the data, encryption at rest only helps against stolen disks and backups.
- Write-only (no read-back) is the norm: GitHub, GitLab hidden variables, and Buildkite all refuse to show a value after it is saved.

### Storing secrets on the server: Postgres and Rust specifics

Researched 2026-11-25. Nothing here is built.

**What others do with the key:**

| System | Values in | Cipher | Key kept in |
|---|---|---|---|
| GitLab | Postgres rows | AES-256-GCM | `db_key_base` in `gitlab-secrets.json`, outside the DB; rotating it is a project of its own |
| GitHub (its own app DB) | MySQL columns, via Rails Active Record Encryption | AES-256-GCM, random IV | root key in Vault, with a separate key derived per column ([GitHub blog](https://github.blog/engineering/infrastructure/why-and-how-github-encrypts-sensitive-database-columns-using-activerecordencryption/)) |
| Rails (default) | any DB | AES-256-GCM, random IV; old keys listed as `previous` for rotation | app credentials file |
| Jenkins | `credentials.xml` | AES | `secrets/master.key`, on the same disk |
| Woodpecker | its DB | AES, or Tink with rotation; off by default | env var or key file |
| Kubernetes | etcd | `aesgcm`, `secretbox`, or `kms` v2 (a key per secret, wrapped by KMS) | config file or an external KMS |

**Postgres has no built-in answer:**
- **No transparent data encryption in core,** as of PostgreSQL 18. Percona's `pg_tde` needs Percona's patched server; storage-hook patches are under review on pgsql-hackers ([wiki](https://wiki.postgresql.org/wiki/Transparent_Data_Encryption)). The docs' own options are disk encryption (LUKS, dm-crypt) and `pgcrypto` ([encryption options](https://www.postgresql.org/docs/current/encryption-options.html)).
- **`pgcrypto` runs inside the server,** so the key and the plaintext reach Postgres in every query. Keys written as literals can show up in `pg_stat_activity` and the server log. Bound values are logged in full by default whenever `log_statement` or `log_min_duration_statement` logs a statement: `log_parameter_max_length` defaults to `-1` ([config](https://postgresqlco.nf/doc/en/param/log_parameter_max_length/), [commit](https://postgresql.org/message-id/E1jK599-0004hg-8V%40gemulon.postgresql.org)). An admin turning on slow-query logging would then write secrets to disk.
- **So encrypt in the Kiln server process,** and send Postgres only ciphertext. Then logs, WAL, replicas, `pg_dump` and backups only ever hold ciphertext. sqlx binds parameters rather than inlining them, and maps `Vec<u8>` to `bytea`.
- **Disk encryption is still worth recommending** for the database volume, against stolen disks. It does nothing against someone who can query.

**Binding a ciphertext to its row.** Associated data (AEAD's "AD") stops a value being copied into another project's row and decrypted there. Tink's docs give the same example: a user ID as associated data "prevents an attacker from moving medical history from one user to another" ([Tink AEAD](https://developers.google.com/tink/aead)). The pgsql-hackers discussion on column encryption adds the catch: it only works if the associated data comes from what the *application* expects, not from columns read back from the same row, because a malicious DBA controls those too ([thread](https://postgresql.org/message-id/4e00941c1028e6760da23e8f0ed42f2873bdf923.camel%40vmware.com)). Kiln knows which org, project and name it asked for, so it builds the AD from those. Rolling a secret back to an older version's ciphertext stays possible for someone with write access to the DB. The audit trail records versions, so that can be detected.

**Envelope encryption details:**
- **One data key (DEK) per secret version,** random, used for exactly one encryption. This sidesteps AES-GCM's nonce limit: with random 96-bit nonces NIST caps a key at 2^32 encryptions ([AWS on the bounds](https://aws.amazon.com/blogs/security/how-aws-kms-and-aws-encryption-sdk-overcome-symmetric-encryption-bounds)), and a 2024 paper argues random 96-bit nonces shouldn't be allowed at all ([ePrint 2024/1111](https://eprint.iacr.org/2024/1111.pdf)). One encryption per key makes nonce reuse impossible.
- **The DEK is wrapped by a key-encryption key (KEK)**, and the wrap gets associated data too (`kek_id`, org, project, name). Tink's envelope AEAD had exactly this hole: unauthenticated metadata on the wrapped DEK could be changed undetected ([Tink issue](https://developers.google.com/tink/issues/envelope-aead-malleability)). AWS KMS calls the same thing an *encryption context* and "strongly recommends" it ([GenerateDataKey](https://docs.aws.amazon.com/kms/latest/APIReference/API_GenerateDataKey.html)).
- **Rotating the KEK rewraps DEKs only.** A `kek_id` column lets old and new KEKs coexist during the rotation, as Rails' `previous` keys do. GitLab's single `db_key_base` is what makes its rotation hard.

**Where the KEK lives, behind a trait:**
- **v1, a key file** named in the server config: 32 random bytes, mode 0600, never in the DB or its backups. The server refuses to start if secrets exist and the key is missing (as Woodpecker does).
- **Later, a KMS:** AWS KMS (`aws-sdk-kms`, `GenerateDataKey` with an encryption context), GCP KMS, Vault Transit. Then the KEK never sits on the server's disk or in its memory, which is the lesson from CircleCI.

**Rust crates.** Both `ring` 0.17 and `aws-lc-rs` 1.19 are already compiled into `kiln-server` today (rustls, `object_store`, `kiln-forge`), so neither adds a build cost.

| Crate | For | Notes |
|---|---|---|
| `aws-lc-rs` | the AEAD | AWS's fork of BoringSSL, and rustls' default provider since 0.23 ([rustls](https://github.com/rustls/rustls)). Has `RandomizedNonceKey`, which generates nonces itself ("prefer this type in place of `LessSafeKey`"), and AES-256-GCM-SIV, which survives a repeated nonce. FIPS-validated builds exist. Needs cmake and a C compiler, which the server build already has. |
| `ring` 0.17 | the AEAD, the alternative | Now kept by the rustls team, security fixes only; the "unmaintained" advisory was withdrawn ([RUSTSEC-2025-0007](https://rustsec.org/advisories/RUSTSEC-2025-0007)). No random-nonce helper: `LessSafeKey` with nonces from `SystemRandom`, which is safe with a key per value. |
| RustCrypto `aes-gcm`, `chacha20poly1305` | the AEAD, pure Rust | Audited by NCC Group in 2020 with no findings ([report](https://www.nccgroup.com/research/public-report-rustcrypto-aesgcm-and-chacha20pluspoly1305-implementation-review/)). `XChaCha20Poly1305` has 192-bit nonces, safe to pick at random. A third crypto stack in the tree. |
| `secrecy` 0.10 + `zeroize` | plaintext in memory | Already a dependency. `SecretBox` keeps the value on the heap, has no `Debug`/`Display`, and wipes it on drop. It doesn't stop clones, copies made by serde or the allocator, swap, or core dumps. |
| `aws-sdk-kms` | the KMS backend, later | Only behind a cargo feature, so self-hosted builds don't carry it |

Not chosen: Google Tink for Rust (unofficial and barely maintained), `age` (made for files, not rows), `pgcrypto` (above).

**Keeping plaintext out of memory dumps.** The server and the runner's supervisor both hold plaintext briefly. Prior art: Bitcoin Core and others `mlock` secret buffers and mark them `MADV_DONTDUMP`; the `os-memlock` crate wraps both ([docs](https://docs.rs/os-memlock)). A simpler process-wide step is `prctl(PR_SET_DUMPABLE, 0)` at startup. It turns off core dumps, and also stops other processes of the same user from attaching with `ptrace` or reading `/proc/<pid>/mem`, which matters for the runner supervisor on the host executor.

**Where the plaintext exists:** server memory while releasing a secret to a job, TLS to the runner, the supervisor's memory, and the granted step's tmpfs file. Never in Postgres, logs, the IR, cache keys or API responses. All of it is in `kiln-store` and `kiln-server` (AGPL), so the CLI links none of it. Client-side encryption (proposal 14) would be the one exception, and its crate would have to be Apache- or MIT-licensed.

### OIDC (milestone 4 today)

- **GitHub, GitLab (`id_tokens:`), Buildkite and CircleCI** all issue per-job JWTs. GitLab lets each job name its audience; GitHub has one per request.
- **The most common misconfiguration is a trust policy with no `sub` condition**, so that any repository using the same issuer can assume the role ([Tinder security](https://lifeattinder.com/blog/identifying-vulnerabilities-in-github-actions-aws-oidc-configurations)). Next come wildcards over org names that someone else can register after a rename. GitHub started issuing immutable, ID-based `sub` claims for new repositories in July 2026 (secondary sources: [AWS Builder Center](https://builder.aws.com/content/3Gkby3FG8juxMqEXkwPzk5hsPz3/github-oidc-changes-that-can-break-aws-deployments/), [Classmethod](https://dev.classmethod.jp/en/articles/try-github-actions-oidc-immutable-subject-claim/)).
- **Kiln can design `sub` well from day one.** Use stable IDs rather than names, put org, project, ref and pipeline in the claims, and make the audience required per grant (`identity: { audience: ... }`, as pipeline-format.md already says).
- **Trusted publishing** on PyPI, npm and crates.io doesn't trust a self-hosted issuer (ci-migration README, blockers 3–4). Kiln's OIDC reaches clouds and Vault, not registries.

### Local runs

- **act** reads `.secrets` by default and borrows the user's `gh auth token`.
- **Dagger** reads only from named providers (`env://`, `file://`, `cmd://`, `op://`, `vault://`).
- **`op run`** resolves references and masks.

The ask in pipeline-format.md, "never from production by default", fits Dagger's model: nothing is read unless the user names its source.

## Proposals for Kiln (to decide in milestone 3 planning)

Ordered by what stops the attacks above, most first. Revised 2026-11-25 after the per-step and parallel-execution questions; the earlier list ranked per-step isolation too high.

**What stops real attacks:**

1. **Bind secrets to refs and events on the server,** not only to projects. GitHub's roadmap, GitLab's protected variables and Buildkite's policies all do this, and it's what stops GhostAction. Proposed: a secret has an optional rule (CEL, Kiln's expression language), such as `ref.protected` or `event.type == "push" && ref.name == "main"`. Without one, it is released to every non-fork run of the project.
2. **Fork pull requests get no secrets** (KIL-7), checked on the server when it plans a run, and tested (Travis CVE).
3. **Grants per step, documented as exposure control, not isolation.** A secret is kept away from the steps that don't need it, above all from dependency installs, which stops the opportunistic attacks (Codecov, Shai-Hulud). A job-level `secrets:` is shorthand for granting every step, for jobs that need a secret throughout. The docs say plainly that code that ran earlier in the same job can still reach a granted step, and that the boundary is the job.
4. **Document the separate-job pattern** for publish and deploy: build without secrets, then publish in a job that `needs:` the build and gets only its `files:`. It needs nothing new, and it's the only real isolation for high-value secrets. Make it easy and show it in the examples, but don't count on most teams using it.
5. **Short-lived credentials (OIDC) for clouds and Vault**, possibly moved up from milestone 4. A stolen token that expires in minutes matters more than any separation scheme. Registries (PyPI, npm, crates.io) still won't trust a self-hosted issuer.
6. **Mask the job's whole output stream** on the runner, from the moment a secret is released until the job ends: every step, background processes and service logs, not only the granted step. Also each line of a multi-line value, the common encodings (base64, URL, JSON-escaped), and job values (`outputs:`), so a secret can't leave through a typed output. Refuse a secret too short to mask when it's saved, rather than warn on every run (GitLab refuses, Buildkite warns). Masking still only guards against accidents.
7. **Warn about leftover processes** before a granted step (`docker top`), naming the step that left them and the secrets now present. A pipeline can opt in to stopping them first.
8. **Isolate parallel work on host runners.** Parallel jobs on one host executor run as one OS user. Run host jobs one at a time when any has a secret, give each job slot its own OS user, or document a host runner as one trust domain.

**Hygiene and correctness:**

9. **A missing secret is an error, and names match exactly.** Concourse does this. GitHub and act give an empty string.
10. **`kiln run` reads only what it is told to.** No default secrets file, and never the user's `gh` token. Proposed: Dagger-style sources, `--secret NAME=env:VAR|file:PATH|cmd:"…"`, or a prompt when nothing is named and stdin is a TTY.
11. **Secrets arrive as files,** with an `env:` mapping for tools that want a variable. Proposed: `/run/kiln/secrets/<NAME>` on a tmpfs, written just before the granted step and removed after it. `docker exec --env` remains possible for the mapping, and keeps values out of `docker inspect` because they aren't set at container creation.
12. **Never cache a step that reads a secret, and never put a secret into a key.** Add a test.
13. **Secrets belong to an org.** The encryption key sits behind a small trait: a local key file for self-hosted, a cloud KMS for hosted ([ADR-0011](../adr/0011-multi-org.md#self-hosted-and-saas)). Forge connections keep their tokens here too (KIL-44).
14. **Values are write-only.** The API never returns a value after it is saved: no `GET` of the value, and no UI reveal. Possibly also client-side encryption, as GitHub does it: the CLI encrypts to a server key, so values never travel in clear text through proxies or request logs.
15. **The server sends a job only the secrets it was granted, as late as possible.** Two options: in the `Sync` job payload, encrypted to the runner's Ed25519-derived key (ADR-0013 lists "encrypting secrets to the runner's key" as not yet); or fetched by the supervisor with the job token just before the granted step (Buildkite, Concourse, GitLab).
16. **Refuse secrets interpolated into pipeline values.** Buildkite refuses an upload that contains a secret. Kiln's CEL should refuse `secrets.X` in `env:`, names, `if:` and outputs at compile time, and secrets are never values in the IR. The grant is the only way in.
17. **AI triage never sees secret values.** It reads masked logs only. Grants and outputs show names, never values. Agents run in jobs only as ordinary granted steps (PromptPwnd).
18. **Rotation and audit from the start:**
    - each secret records who set it and when, and which runs used it (an audit row per release to a job, so N matrix instances are N rows);
    - one command lists everything a project can reach, for rotating after an incident (CircleCI);
    - leaked Kiln tokens keep their prefixes for scanners.

**Later:**

19. **Egress limits.** A component's `network:` allowlist is already designed. Enforcing it is the defence that stops the Codecov and GhostAction pattern; masking doesn't. That likely needs the microVM executor or a proxy, so it is milestone 4 or later. Record it as the plan.
20. **Component steps in their own container, when components ship.** A secret-granted component step could run as a separate container sharing only the workspace, as Woodpecker's plugin-only secrets do. This is worth less than the first version of this research claimed:
    - the auth components that motivated secrets in milestone 3 (`npm-auth`, `maven-settings`) exist to *hand* credentials to the job container, by writing `.npmrc` or `settings.xml`;
    - publish tools run project code anyway (`npm publish` lifecycle scripts unless `--ignore-scripts`, `build.rs` under `cargo publish`);
    - it doesn't exist on host or VM executors.

    It protects notify, upload and deploy-API steps that run fixed code. Not part of milestone 3.
21. **Parallel steps, if ever added, run as separate containers,** so per-step grants keep meaning something between them. Today parallelism is jobs, and for secrets that's the model to keep.

## Open choices for the planning

Planned 2026-11-25 in [docs/design/secrets.md](../design/secrets.md) and [ADR-0018](../adr/0018-secrets-storage.md). Decided with the user: choices 1 (local, then static, then OIDC in milestone 3), 2 (an optional CEL rule per secret), 3 (per step, with a job-level shorthand) and 6 (files by default, with an env mapping; sent in the job assignment). Recommended in the plan and not contested: 7 (encodings, refuse values under 8 bytes), 8 (a key file in v1, KMS later), 10 (`aws-lc-rs`). Left open for the team then, and settled while building: 4 (warn only, S2: leftover processes are reported, not stopped) and 9 (`env:`, `file:` and `cmd:`, all in S1). Choice 5 is decided as: one job at a time with secrets on a host runner (S5). All six phases were built by 2026-11-27.

1. **Which kinds go into milestone 3:** local secrets (`kiln run`), static server secrets, OIDC federation (milestone 4 today)? Auth components (`npm-auth`, `maven-settings`) need the first two. Every incident above argues for OIDC, but registries don't trust self-hosted issuers.
2. **Release rules (1):** CEL rules per secret, or fixed flags (protected refs only, events), or environments with approvals (GitHub, GitLab), which aren't designed yet?
3. **Grants (3):** per step with a job-level shorthand, or per job only (GitHub, GitLab, CircleCI)?
4. **Leftover processes (7):** warn only, or also stop them before a granted step by default (breaks `server &` across that step)?
5. **Host runners (8):** one job at a time when secrets are involved, a user per slot, or one trust domain, documented?
6. **Delivery (11, 15):** files by default, or environment variables by default with files on request? And pushed in the job payload, or fetched per step?
7. **Masking (6):** which encodings, the minimum length, and refuse or warn on short values?
8. **Key management (13):** a key file in v1 with KMS later, or KMS from day one? Does the server generate the key file on first start, or does an admin command create it? Client-side sealed boxes (14) now, later, or never?
9. **Local sources (10):** which providers in v1 (`env:`, `file:`, `cmd:`; `op:` and Vault later)?
10. **AEAD crate:** `aws-lc-rs` (random nonces handled, GCM-SIV, FIPS, already built), `ring` (already built, security-only upkeep), or RustCrypto (pure Rust, a third stack)?
