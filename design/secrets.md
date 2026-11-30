# Secrets (milestone 3): design and phases

Tracks the secrets work for milestone 3 (ARCHITECTURE.md, Milestones): pipelines get credentials for private registries, publishing, deploys and notifications, in `kiln local run` and on the server, plus short-lived OIDC identity for clouds and Vault. Planned 2026-11-25, from the research in [design/research/secrets.md](research/secrets.md): a dozen CI systems, eight incidents, and Postgres and Rust specifics. Phase S1 (grants and local secrets in `kiln local run`) was built on 2026-11-25, S2 (masking hardening and leftover processes) and S3 (storage, API and CLI on the server) on 2026-11-26, S4 (releasing secrets to jobs) and S5 (host runners, the job boundary) on 2026-11-27, and S6 (OIDC identity, researched in [design/research/oidc.md](research/oidc.md)) the same day.

Decided with the user on 2026-11-25:
- **Kinds:** local secrets (`kiln local run`), then static secrets stored on the server, then OIDC identity as the last phase. OIDC moves into milestone 3 from milestone 4.
- **Release rules:** a stored secret can carry an optional CEL rule over the run's event, such as `event.is_default_branch || event.type == "tag"`. Without one, it is released to every run of its project that isn't from a fork.
- **Grants:** per step, with a job-level shorthand that grants every step. The long form is `{ name, env }`.
- **Delivery:** a file per secret by default, with a mapping to an environment variable on request.

Storage decisions: [ADR-0018](adr/0018-secrets-storage.md).

Each phase ends with something that runs. After every phase, `just test` (with `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB` on) and `kiln local run --network host` on Kiln's own pipeline must pass.

## 1. What this protects, and what it doesn't

**Protects against:**
- **Accidental leaks:** a value printed to the log, plain or encoded, from a step, a background process or a service.
- **Opportunistic theft during installs.** Malicious packages (Codecov, Shai-Hulud, most npm malware) grab the environment and readable files as soon as they run, and leave. A secret granted only to the publish step isn't there to grab during `npm install`.
- **A pipeline change pushed to a branch.** A secret with a rule like `event.is_default_branch` isn't released to the branch's run (GhostAction). The rule is evaluated by the server against the event, never by the pipeline, so a pipeline change can't loosen it. Kiln has no protected refs yet; when forges report them, `event.protected` can join the rule's variables.
- **Fork pull requests,** which get no secrets. The server checks this when it assigns a job, whatever the forges do, and the check is tested (Travis CVE-2021-41077).
- **A stolen database, backup or replica.** Postgres only ever holds ciphertext, and the key isn't in the database.

**Doesn't protect against:**
- **Code that ran earlier in the same job,** if it targets a later step. Steps share one container (execution.md, section 3), so a process left behind can read the granted step's environment and files, or replace the tools the step runs. **The job is the boundary.** To keep a secret away from code you don't trust, put the step that uses it in its own job, which gets only the `files:` it declares (section 7).
- **Code that is handed a secret and sends it somewhere.** Masking catches accidents, not attackers. Egress limits are later work.

## 2. Pipeline syntax

```yaml
jobs:
  publish:
    needs: [build]
    secrets: [NPM_TOKEN]                 # shorthand: every step of the job gets it
    steps:
      - run: npm publish --ignore-scripts
  deploy:
    steps:
      - run: ./scripts/fetch-config      # no secrets
      - run: ./scripts/deploy
        secrets:
          - DEPLOY_KEY                   # a file: /run/kiln/secrets/DEPLOY_KEY
          - { name: SLACK_TOKEN, env: SLACK_TOKEN }   # also mapped to $SLACK_TOKEN
```

- **Names match exactly** and follow the env-name rules. A granted secret that has no value fails the job before it runs, rather than becoming an empty string as on GitHub and in act.
- **There is no `secrets` variable in CEL.** A value can never reach `env:`, `if:`, names or outputs, and is never in the IR. The grant is the only way in (Buildkite refuses uploads that contain a secret for the same reason).
- **A step that has a secret is never cached.** Setting `cache:` on it is a compile error, as it is for `push:`. Secrets never go into a cache key.
- **Components will declare what they need** (`needs: { secrets: [...] }`, pipeline-format.md, section 10), and the compiler will check the step's grants against that. Components aren't built yet (KIL-96, [components.md](components.md)).

## 3. Delivery and masking

- **Files.** Before a granted step runs, each of its secrets is written to `/run/kiln/secrets/<NAME>` in the job container, on a tmpfs, mode 0400, owned by the user steps run as; the value goes through `docker exec -i`'s stdin. They are removed when the step ends. On the host executor, the directory is `<run dir>/secrets/<job>`, mode 0700, removed with the job. `$KILN_SECRETS` points to the directory on both executors, in every step; it holds only the running step's secrets.
- **Env mapping** is set by the step's shell wrapper from the file, trailing newlines kept, before the script runs. No value passes through the docker CLI's environment (so a name like `DOCKER_PASSWORD` is fine, KIL-65), and none is on a command line or in `docker inspect`. On the host, the variable is set on the step's process.
- **Outputs.** A step fails (`bad_output`) if one of its `outputs:` contains a granted value: outputs are printed in the summary and passed to other jobs in the clear.
- **Masking covers the job's whole output,** from the moment a secret is released until the job ends: every step, setup, background processes and service logs, not only the granted step. Matching is on:
  - the exact value, and each line of a multi-line value, trimmed (lines under 4 bytes, such as `{`, are left out);
  - base64, standard and URL-safe, from any of the three byte offsets: only the characters made of the value's bits alone are matched, so a value inside a longer base64 string, such as Docker's `auth` (`user:password`), is masked too;
  - URL-encoded (spaces as `%20` or `+`) and JSON-escaped forms, the latter also with non-ASCII as `\uXXXX`, as Python writes it;
  - encoded forms shorter than 8 bytes are left out. Values are replaced by `***`.
- **Masked as bytes, before lines.** Executors mask each stream of a process's output (a step's, a service's) as it arrives, in pieces of any size, before splitting it into lines (`MaskStream`, in `crates/kiln-executor/src/mask.rs`, on aho-corasick). The masker holds back only bytes that could still be the start of a value. No needle contains a raw newline, so it never holds a complete line: lines show up when they end, as before, and no idle timer is needed. Lines are cut at 64 KiB after masking, so a cut never splits a value. The engine masks every line it reports once more, which covers Kiln's own messages too, such as errors that quote a command's output; masking twice changes nothing. Whatever the pieces, the result is what masking the whole output at once gives: a property test and the `mask` fuzz target check that.
- **Values shorter than 8 bytes are refused,** when stored and when `kiln local run` reads them, because they can't be masked without hiding ordinary output (GitLab refuses too; Buildkite warns on every run). So is a multi-line value none of whose lines is 4 bytes or more, since none of its lines would be masked (`kiln_executor::unmaskable`).
- **Not masked yet: wrapped base64.** `base64` wraps at 76 columns and `openssl base64` at 64, so the base64 of a value over about 57 bytes (a PEM key put in a Kubernetes Secret) is split over lines and none of them matches. GitHub, GitLab and Buildkite don't mask it either. Left for KIL-87.
- **Masking happens before logs leave the machine:** in the executors and the engine, for `kiln local run`'s log files and events alike. The runner runs the engine in its job process, so the lines it turns into `LogChunk`s are already masked; it has no masker of its own. The log hub never stores a value.
- **Leftover processes.** Before a step that has secrets, the engine asks the executor for processes earlier steps left running. If there are any, it logs a warning in that step's log naming the steps that left them and the secrets now present, and runs the step: it only warns. Docker records each step's process group in the container and lists `/proc` there; the host checks the process groups of the steps it ran, so a host process that left its group isn't found.

## 4. Storage on the server

Full reasoning: [ADR-0018](adr/0018-secrets-storage.md) and the research doc's "Storing secrets on the server".

- **Tables** (`crates/kiln-store/migrations/20261126000001_secrets.sql`, org-scoped like every table):
  - `secrets`: org, project (NULL for an org-wide secret), name, CEL rule, version, and the current value sealed: `format`, `kek_id`, wrapped data key, ciphertext. Created and updated by and when. Unique on org, project and name (NULLs not distinct). Only the current value is kept; a new one counts the version up, and is written only if the version is still the one it was sealed for.
  - `secret_releases`: one row per secret per job it was released to: the job, its attempt, the step, the secret's scope, name and version, and when. It names the secret rather than referencing it, so the audit trail outlives a deleted secret; it goes with the job's run. S4 writes it.
  - S6 added `oidc_keys` (the issuers' signing keys, server-wide, sealed the same way) and `identity_releases` (every OIDC token signed: job, attempt, step, grant, audience, `jti`, key and lifetime); see section S6 and server-state.md.
- **Envelope encryption in the server process** (`crates/kiln-server/src/secrets.rs`). Each value gets a fresh random 256-bit data key, which encrypts it once with AES-256-GCM. The KEK wraps the data key, also with AES-256-GCM. Postgres receives only ciphertext, so logs, WAL, replicas and dumps hold nothing readable.
- **Associated data** binds each ciphertext to org, project, name and version, built from what the server asked for, not from the row. The wrap is bound to the same context plus `kek_id`. A row copied into another secret fails to decrypt.
- **The KEK** comes from a key file in v1, behind an async `KeyWrap` trait so KMS backends can come later: one line of base64 holding 32 bytes, refused if its group or others can read it. `KILN_SECRETS_KEY_FILE` or `secrets.key_file` names it; `kiln-server generate-key FILE` writes one with mode 0600 and never replaces a file. Its `kek_id` is a hash of it.
- **Rotation** (`secrets/rotate.rs`): `secrets.old_key_files` (`KILN_SECRETS_OLD_KEY_FILES`) only open; `kiln-server rotate-key` rewraps every data key with the primary and reports rows it can't. The server refuses to start if secrets are stored and no key is configured, or a row's key isn't configured, and warns while old keys still wrap data keys. Operator steps: self-hosting.md, Secrets.
- **Crates:** `aws-lc-rs` (`RandomizedNonceKey` with `AES_256_GCM`), already built into `kiln-server`; `secrecy` and `zeroize` for plaintext and keys in memory. No `pgcrypto`.
- **Values are write-only.** The API (`PUT`, `PATCH`, `DELETE` and `GET` under `/orgs/{org}/secrets/{name}` and `/orgs/{org}/projects/{project}/secrets/{name}`, list at `/orgs/{org}/secrets`) and the CLI (`kiln secret set|list|edit|delete`) never return one after it is saved, and no error quotes one. Values up to 48 KiB; `unmaskable` values are refused; rules must type-check as bool CEL over `event`. A project's secret wins over an org-wide one of the same name.
- **No core dumps.** `prctl(PR_SET_DUMPABLE, 0)` at startup in the server and the runner's supervisor. It also stops processes of the same user from attaching with `ptrace` or reading `/proc/<pid>/mem`.

## 5. Releasing secrets to a job

When the server assigns a job (`crates/kiln-server/src/runners/secrets.rs`), it takes the secrets granted to the job's steps that will run: a step whose `if:` is false for what the server knows (the event, vars, the results of the jobs it needs) needs nothing, as in `kiln local run`. Then:

1. **Forks get nothing.** If the run's event is from a fork, no secrets are released, and the job fails with a message saying so. Forges drop fork pull requests today (forges.md), but the check stands on its own and is tested.
2. **Find each secret,** in the project first and then in the org.
3. **Check its rule** against the run's event. A secret that is missing, or whose rule denies the run, fails the job with `secret` before it reaches the runner, naming the secret, the rule and the first step granted it. A server without a key file fails it as `setup`, an error, since the fault is the server's.
4. **Decrypt it** and add it to the assignment once, by name (`JobAssignment.secrets`); the job's IR says which steps get it. The supervisor hands the values to the job process in `JobStart` and wipes its copies; the job process gives each step only its own grants. These, and the short-lived OIDC tokens it is handed (S6), are the only credentials the job process holds (execution.md, section 9). Values that aren't UTF-8 are refused.
5. **Write `secret_releases` rows:** one per secret, step granted it and attempt. A matrix instance is a job of its own, so N instances are N sets of rows, and a retried job writes its rows again with the next attempt.

## 6. Phases

### Phase S1: Grants and local secrets in `kiln local run` (done 2026-11-25)
- [x] Compiler: `secrets` on jobs and steps (`crates/kiln-pipeline/src/compile/steps.rs`). The job-level form expands into every step; a step's own grant of the same name wins. Errors for empty lists, bad names, duplicates, built-in variable names, two secrets mapped to one variable, a variable also set in `env:`, and `cache:`.
- [x] IR: `Step.secrets` (`proto/kiln/v1/pipeline.proto`, field 13): `StepSecret { name, env }`, names only.
- [x] Engine: `Options::secrets`, values by name (`crates/kiln-engine/src/lib.rs`); each step gets what the IR grants it. Values stay out of `user_env` and `cache_key`, and a granted step is never looked up in or stored to the cache. A granted secret with no value fails the job (`setup`) before it starts. `granted_secrets()` lists what a run needs.
- [x] Executors: `StepSpec::secrets` and `JobSpec::secrets` (`crates/kiln-executor`): the tmpfs for Docker, the 0700 directory for host, the env mapping in the wrapper.
- [x] `kiln local run --secret NAME=env:VAR`, `NAME=file:PATH` or `NAME=cmd:COMMAND` (`crates/kiln/src/run/secrets.rs`). `env:` and `file:` are taken exactly; `cmd:` drops one trailing newline. A granted secret without a `--secret` is prompted for on a TTY, and otherwise is an error before the run starts. A `--secret` nothing is granted gets a warning and isn't read. Grants of jobs and steps whose `if:` is already false for the event aren't asked for (one that depends on other jobs' results is). The variables `env:` sources read are removed from host steps' environment, so only a granted step sees the value. (Until S4 shipped, a granted job on a runner failed before it started; the server now supplies secrets.) Nothing is read that wasn't named: no default secrets file, and never the user's `gh` token.
- [x] Masking v1: `Masker` (now in `crates/kiln-executor/src/mask.rs`, Apache-2.0, so the runner can use it too) for exact values and each line of a value, overlaps merged. Applied to the job's events and log files: steps, setup and services.

**Done when:** in `kiln local run`, a granted step reads `/run/kiln/secrets/X` and, when mapped, `$X`; the step before and the step after can't; the value is masked in the logs; the step isn't cached; and the compile errors have tests.

### Phase S2: Masking hardening and leftover processes (done 2026-11-26)
- [x] `Masker`: the encodings in section 3; values split across chunks (masked as bytes, before lines are split and cut at 64 KiB); the whole job stream, including setup and services. Moved to `crates/kiln-executor/src/mask.rs`.
- [x] No masker in the runner: the engine masks in the job process before `Events::log` and `Events::service_log` see a line, so `LogChunk`'s "secrets already masked" holds. The runner's own setup chunks (`crates/kiln-runner/src/assignment.rs`) are checkout errors, which hold no secret. S4's end-to-end test of the stored log checks it on a real runner.
- [x] Values under 8 bytes are refused by `kiln local run` (`kiln_executor::unmaskable`); whitespace around a value doesn't count, and a multi-line value needs a line of 4 bytes or more.
- [x] The leftover-process warning before a granted step: a warning only.

**Done when:** tests print a secret from a background process, base64-encoded, URL-encoded, JSON-escaped, split over two chunks, and from a service, and every one is masked. The warning appears when `server &` is still running.

### Phase S3: Storage, API and CLI on the server (done 2026-11-26)
- [x] Migration with the two tables (`crates/kiln-store/migrations/20261126000001_secrets.sql`; no `secret_versions`, only the current value is kept) and `crates/kiln-store/src/secrets.rs`.
- [x] Crypto in `crates/kiln-server/src/secrets.rs` and `secrets/`: envelope encryption, associated data, the `KeyWrap` trait, the key-file implementation (`keyfile.rs`), the key ring and rotation (`rotate.rs`).
- [x] Config: `secrets.key_file`, `secrets.old_key_files`, `KILN_SECRETS_KEY_FILE` and `KILN_SECRETS_OLD_KEY_FILES`. The refusals to start and the warnings. `kiln-server generate-key FILE` and `kiln-server rotate-key`. `PR_SET_DUMPABLE` at startup.
- [x] API (`crates/kiln-server/src/api/secrets.rs`, wire types in `kiln-api`): set (create or replace), change the rule, delete and list, for org and project secrets. Rules are type-checked as bool CEL; values `unmaskable` refuses, or over 48 KiB, are refused; 503 without a key.
- [x] CLI: `kiln secret set|list|edit|delete` (`crates/kiln/src/secrets.rs`). A value comes from `--file`, stdin or a prompt, never from an argument; `--org-wide` for an org-wide secret.

**Done when:**
- the encryption round trip works;
- a ciphertext copied to another project's row fails to decrypt;
- rotating the KEK rewraps and every value still decrypts;
- no API response contains a value;
- a `pg_dump` of the test database contains no plaintext.

### Phase S4: Releasing secrets to jobs (done 2026-11-27)
- [x] The release steps in section 5, when the server builds a job assignment (`crates/kiln-server/src/runners/secrets.rs`, called from `runners.rs`); a refused job ends through the same path as an assignment that fails.
- [x] Protocol: `JobAssignment` field 19, `repeated SecretValue { name, value [debug_redact] }` (`proto/kiln/runner/v1/runner.proto`): each value once, by name, since the job process holds them all from `JobStart` anyway and the IR has the grants. The runner maps it into `Options::secrets` (`crates/kiln-runner/src/job_process.rs`).
- [x] A reason code `secret` (a failure), for a missing or denied secret, on the server and in `kiln local run` (where a missing secret was `setup`); migration `20261127000001_secret_release.sql` adds it.
- [x] `secret_releases` rows, with the job's `attempt`. `PR_SET_DUMPABLE` in the supervisor and the job process. Values as `SecretString` in the job process; the supervisor's copy and the pipe's frames are wiped.

**Done when,** end to end on a test server with a real runner:
- a granted step gets the value;
- a branch run denied by `event.is_default_branch` fails with a clear message;
- a fork event gets nothing;
- the audit rows are written;
- the stored log is masked.

### Phase S5: Host runners, and the job boundary in the docs (done 2026-11-27)
- [x] A job that has secrets and may run on the host executor (`kiln_pipeline::may_run_on_host`: `runs-on` names macOS or Windows, and no literal image) is marked `alone` when its run is planned (`jobs.alone`, migration `20261127000002_jobs_alone.sql`). Dispatch gives a runner such a job only when it holds no other job, and nothing else while it holds one; a job being cancelled still counts, since its steps run on through the grace. A busy runner whose oldest candidate must run alone gets nothing newer until it drains, so the job isn't passed over for as long as work keeps coming. A per-runner lock in the leasing transaction (`RunTx::runner_load`) keeps two syncs from both finding it free. Separate OS users per job slot can come later.
- [x] Docs:
  - "the job is the boundary", with a build-then-publish example, `docs/examples/kiln-pipeline-secrets.yaml`, which a test compiles (`the_docs_examples_compile`);
  - pipeline-format.md and execution.md updated;
  - `kiln secret` in the reference (`docs/content/reference/cli.md`, generated).
- Left as it is: a host job *without* secrets may still run beside a Docker job that has some, and the runner's user can reach that job's container through Docker. Run host jobs on runners of their own when that matters.

**Done when:** two host jobs, one with secrets, never overlap; and the examples pass `kiln validate`.

### Phase S6: OIDC identity, Kiln as the issuer (done 2026-11-27)

Decided with the user on 2026-11-27, from [design/research/oidc.md](research/oidc.md); the record is [ADR-0019](adr/0019-oidc-issuer.md).
- [x] **One issuer per org,** `<oidc.issuer_url>/oidc/<org ID>` (`public_url` by default), serving a minimal discovery document and a JWKS without authentication, built from configuration. `kiln-server oidc export` writes them for hosting where clouds can reach them.
- [x] **RS256 keys** (Azure takes no other; the plan said ES256), server-wide in `oidc_keys`, the private half sealed by the secrets keyring. `kiln-server oidc rotate-key` publishes the next key a day before it signs; `--now` for a leaked key.
- [x] **The grant** is `identity: { audience }` or a list of `{ name, audience }`, on a step or a job; the audience is required.
- [x] **Delivery:** a file per grant in `/run/kiln/identity` (a tmpfs in containers), `$KILN_IDENTITY_TOKEN_FILE` naming the first.
  - Tokens live **5 minutes** (the plan said the step's timeout). The job process fetches each again at 80% of its life, from the supervisor, which calls `MintIdentity` with the job token, so nothing in the job can mint.
  - Tokens are masked (the masker now takes values while a job runs) and recorded in `identity_releases`.
- [x] **Claims:** `sub` is `org:NAME@ID:project:NAME@ID:ref:REF`, with the names, IDs, ref, sha, event, run, job and step as claims of their own. A project has one pipeline, so the plan's "pipeline" part is gone. GCP's 127-byte subject limit is met by mapping shorter claims (self-hosting.md).
- [x] **Fork runs get no identity,** checked at assignment and at every mint. There is no Kiln-side release rule: the trust policy is the rule.
- [x] **`kiln local run`** signs nothing: each grant needs `--identity NAME=cmd:…` (run again before the token expires) or `file:…`.

**Done:** a step on a real runner logs in to a real Vault's JWT auth with its token, and a role bound to another project's subject refuses it (`a_step_logs_in_to_vault_with_its_oidc_token`). [docs/self-hosting.md](../docs/content/self-hosting/index.md) shows AWS, GCP, Azure and Vault trust policies that check `sub` and `aud`.

## 7. The job is the boundary

Every system in the research either gives secrets to the whole job (GitHub, GitLab, CircleCI) or gets real per-step isolation from a container per step (Woodpecker, Dagger, BuildKit). Kiln's per-step grants keep a secret away from the steps that don't need it, which stops the common install-time attacks. They don't isolate steps from each other. For high-value secrets, the docs teach this pattern ([docs/examples/kiln-pipeline-secrets.yaml](../docs/examples/kiln-pipeline-secrets.yaml)):

```yaml
jobs:
  build:
    steps:
      - run: npm ci && npm run build && npm pack
        files: [dist/, "*.tgz"]
  publish:
    needs: [build]                       # a fresh container: only build's files, none of its processes
    if: event.is_default_branch
    secrets: [NPM_TOKEN]
    steps:
      - run: npm publish --ignore-scripts ./*.tgz
```

**Host runners.** Jobs on the host executor all run as the runner's OS user, so they can read each other's files. A host job that has secrets therefore runs alone on its runner: dispatch gives it a runner with no other job, and nothing else until it ends (phase S5).

## 8. Not in milestone 3

- KMS backends for the KEK (AWS KMS, GCP KMS, Vault Transit): the `KeyWrap` trait is ready for them.
- Encrypting values in the CLI before they are uploaded (GitHub's sealed boxes).
- Enforcing egress limits (a component's `network:`): planned as a guard component in components phase C3 ([components.md](components.md), section 10).
- Component steps in a container of their own: `runs: container` components, phase C1 ([components.md](components.md), section 5).
- Environments with required reviewers.
- Parallel steps. If they come, they run as separate containers, so grants keep meaning something.
- Reading secrets from external stores at run time (Vault, 1Password) in `kiln local run`, beyond `cmd:`.
- OIDC, later: a supervisor socket that mints the step's granted audiences on demand (SPIFFE style), AWS session tags, ES256 as a second key, protected refs in claims, and a linter for trust policies (ADR-0019).

## 9. Left for the team to settle while building

- The minimum length (8 bytes, `MIN_VALUE`) once real tokens have been tried against the masker.
- Deeper study of other CI systems' maskers, to copy their cases and ideas: KIL-87.
