# Testing: prior art and patterns

Research for the testing overhaul, 2026-11-25: making Kiln's tests deeper, faster and deterministic, and adding GitLab as the third forge. The decisions, made with the user on 2026-11-25, are in [testing.md](../design/testing.md):
- GitLab is the next forge;
- a real GitLab container runs in every test run, as Forgejo's does;
- no test retries, ever;
- property tests, fuzzing, mutation testing and coverage are added.

## Where Kiln started

On 2026-11-24 the suite had 340 tests: 41 s of wall time and 463 s of total test time, on a 12-core machine with nextest. The critical path was real-time waits:

| Test | Time | Why |
|---|---|---|
| `runner::a_runner_cut_off_stops_its_job_before_it_runs_elsewhere` | 40 s | waits out a real 10 s lease, twice |
| `forgejo::forgejo_pushes_and_pull_requests_run_and_report_statuses` | 29 s | a real Forgejo, runs, statuses |
| `runner::a_killed_runners_job_is_requeued_and_finished_elsewhere` | 25 s | a lease expiry |
| `docker::docker_jobs_get_their_own_daemon` | 24 s | dind start |
| a dozen kiln-store tests | about 5 s each | not lease-bound; to profile |

Every lease, retry and backoff deadline comes from Postgres `now()`, so no test can move time forward. Known flakes all came from timing: `long_polls_wake_up_when_a_job_is_queued` has a 1.5 s assert, and the killed-runner and rerun e2e tests fail under load.

## How others test

| | Harness | Third-party services | Flaky tests | What runs when |
|---|---|---|---|---|
| **uv** | `uv-test` crate: `TestContext` with `with_*` builders, a temp dir per test with its own home, cache and config, insta filters (`[CACHE_DIR]`, `[TIME]`), env scrubbed and pinned (`UV_EXCLUDE_NEWER`, a fixed test timestamp) | `test-publish` job publishes to real registries (PyPI test, GitLab, Codeberg, Cloudsmith) with secrets, on main or with a `test:publish` label, never for forks | **no retries** in nextest; HTTP retries inside uv (`UV_HTTP_RETRIES=5`) | a `plan` job diffs paths and sets booleans; labels (`test:extended`, `test:integration`, `test:system`) opt PRs into heavy tiers; main runs everything; a `required-checks-passed` gate job |
| **cargo** | `#[cargo_test]` sandbox per test (`target/tmp/cit/…`, own `home`), `project()` builder, snapbox `str![[…]]` snapshots with `[..]` wildcards, `SNAPSHOTS=overwrite` | registries and git served locally from `support::registry`, `support::git`; `CARGO_CONTAINER_TESTS=1` and `CARGO_PUBLIC_NETWORK_TESTS=1` opt in | none | everything, every PR |
| **Woodpecker** | Go `httptest` servers per forge (`/api/v4/...` routes) and a `fixtures` package of webhook payloads per forge; a generated `Forge` mock for hook handlers | none: mocks only, for six forges | none | everything |
| **python-gitlab** | pytest-docker starts GitLab CE; readiness is "gitlab Reconfigured!" in the logs, then `/-/health`, `/-/readiness`, `/-/liveness`, in a 5-minute budget; a root token seeded with `gitlab-rails runner`; projects, groups and users wiped before the run | a real GitLab, every functional run | none | functional tests in their own job |
| **Buildkite Test Engine** | collects JUnit from any CI | n/a | detect from history, quarantine (keep running, don't block), file an issue, un-quarantine after a clean stretch | test splitting across agents by timing |

### uv's nextest configuration

```toml
experimental = ["setup-scripts"]
[profile.default]
slow-timeout = { period = "10s", terminate-after = 12 }   # 120 s hard stop
[profile.ci]
test-threads = 20
failure-output = "immediate-final"
fail-fast = false
[test-groups]
serial = { max-threads = 1 }
io-bound = { max-threads = 1 }
```

There is no `retries` anywhere. Windows runs are split with `--partition hash:N/3`. Failed runs upload pending snapshots (`INSTA_UPDATE=new`, `INSTA_PENDING_DIR`), so a reviewer can see the diff without running anything. Binaries are built once (`build-dev-binaries`) and the smoke, integration and ecosystem jobs download them. The ecosystem job runs real projects at pinned SHAs (prefect, flask, pydantic-core).

### Test features

uv gates tests by Cargo features (`test-pypi`, `test-git`, `test-python-managed`, `test-crates-io`). When `test-git` is off, the harness puts a failing `git` stub first on `PATH`: a test that needs git fails loudly instead of quietly using the system's. That is the same idea as Kiln's `KILN_REQUIRE_DOCKER`/`KILN_REQUIRE_DB`: no silent skips.

## nextest features (0.9.152, November 2026)

| Feature | Status | Use for Kiln |
|---|---|---|
| Test groups `max-threads`, `threads-required`, `priority` (-100..100) | stable | `serial`; an `e2e` group with `priority` so the long tests start first |
| Per-test overrides (`slow-timeout`, `test-group`, `priority`, `leak-timeout`) | stable | longer limits for the GitLab tests |
| Retries, backoff, `flaky-result = "fail"`, JUnit `<flakyFailure>` | stable | not used: the user chose no retries |
| `--stress-count N` (stress runs exit non-zero if any iteration fails, 0.9.148) | stable | a nightly stress run of the e2e group finds flakes |
| Partitioning `slice:m/n`, `hash:m/n` | stable | not needed at Kiln's size |
| Archives (`cargo nextest archive`) | stable | building once and running on other runners, later |
| Filtersets, including `rdeps(crate)`, `group()` | stable | run only the changed crates and their dependents on PRs |
| Setup scripts (`[scripts.setup]`, exports env through `$NEXTEST_ENV`) | experimental | could start Postgres, Forgejo and GitLab once per run; Kiln starts them before the build instead, so they boot while it compiles |
| Record, replay, rerun (`-R latest`) | experimental | rerun only what failed, locally |

## Determinism and time

- **Tokio's paused clock** (`#[tokio::test(start_paused = true)]`, `tokio::time::advance`) fakes Tokio's timers inside one process only. Kiln's deadlines are in Postgres (`next_attempt_at <= now()`, lease expiry), so a paused Tokio clock doesn't reach them.
- **Turmoil** (Tokio project) and **MadSim** simulate hosts, networks and time in one thread. Both need every dependency to go through their shims; MadSim swaps the runtime with `--cfg madsim`. The S2 team found Turmoil wasn't enough on its own and added libc overrides for time and entropy (`mad-turmoil`). Too invasive for Kiln now: Postgres, Docker and git run outside the process.
- **What fits Kiln:** a `Clock` in the server and store. Queries take the time as a parameter instead of calling `now()`, and the server's loops sleep on the clock. A test clock moves forward on demand and wakes the sleepers. Lease, retry, backoff and schedule tests then take milliseconds, and they can't fail on timing. Tests that span processes (a real `kiln runner` against a test server) keep real time, but wait on events instead of polling against deadlines.

## Deeper testing

- **Property tests** (`proptest`): random inputs with shrinking, plus regression files checked in. They fit pure code with invariants: the pipeline compiler (never panics, plans are deterministic), CEL (eval matches the type check), cron (next fire times move forward and keep their time zone across DST), globs, semver ordering, log masking across chunk boundaries.
- **Fuzzing** (`cargo-fuzz`, libFuzzer, nightly toolchain): coverage-guided, for code that parses untrusted bytes: forge webhook payloads and signatures, pipeline YAML, runner protos, log masking. The seed corpus comes from recorded fixtures. Crashes become ordinary unit tests.
- **Mutation testing** (`cargo-mutants`): changes the code (replaces a function body, flips a comparison) and checks that some test fails. `--in-diff` limits it to a PR's changed lines; `--shard k/n` splits a full run. Slow, so advisory.
- **Coverage** (`cargo-llvm-cov nextest --branch`): line and branch coverage from the same nextest run, as lcov and HTML. It shows where tests are thin, and Kiln doesn't gate on it.

## Forges

### Which one next

| Forge | Users | Tests can run it | Teaches the design |
|---|---|---|---|
| **GitLab** | the most-used self-hosted forge | GitLab CE in Docker: 1.3 GB compressed image, 2–2.5 GB RAM in the memory-constrained setup, minutes to start | the most: merge requests, `refs/merge-requests/<iid>/head`, Standard Webhooks signatures, numeric project IDs |
| Gitea | smaller | seconds to start | little: Forgejo 7+ is API-compatible with Gitea 1.22 (`X.Y.Z+gitea-A.B.C` versions), so the Forgejo adapter mostly applies |
| Bitbucket Cloud | enterprise | no self-hostable instance (Data Center needs a licence), so only a hosted account | much, but untestable offline |

### GitLab facts (docs.gitlab.com, GitLab 19.6, checked 2026-11-25)

**Webhooks**
- Headers:
  - `X-Gitlab-Event` (`Push Hook`, `Tag Push Hook`, `Merge Request Hook`);
  - `X-Gitlab-Token` (the secret, in plain text);
  - `webhook-id`, equal to `Idempotency-Key`, the same across retries and "Resend Request";
  - `webhook-timestamp` (Unix seconds);
  - `webhook-signature`;
  - `X-Gitlab-Event-UUID`, shared by recursive hooks;
  - `X-Gitlab-Webhook-UUID`, `X-Gitlab-Instance` and `User-Agent: GitLab/<version>`.
- **Signing tokens** (GitLab 19.0 behind `webhook_signing_token`, generally available in 19.1) follow the [Standard Webhooks](https://www.standardwebhooks.com/) spec. The header is `webhook-signature: v1,<base64 HMAC-SHA256>` (a space-separated list). The signed string is `{webhook-id}.{webhook-timestamp}.{body}`. The key is the `whsec_` token with the prefix stripped, base64-decoded (32 bytes). Receivers should check that the timestamp is recent. `X-Gitlab-Token` is still sent when a secret token is set, and the docs no longer recommend it for new hooks.
- **Push:**
  - fields are `before`, `after`, `ref`, `checkout_sha`, `commits` (the newest 20 only) and `total_commits_count`;
  - tags send `Tag Push Hook` instead, not a push;
  - a push that touches more than `push_event_hooks_limit` refs (3 by default) sends no webhook at all.
  - Branch deletion and annotated tags aren't documented, so Kiln's recorded payloads settle them.
- **Merge requests:** `object_attributes.action` is one of `open`, `close`, `reopen`, `update`, `approval`, `approved`, `unapproval`, `unapproved` or `merge`. `oldrev` is present on `update` only when code changed. The payload also has `source_project_id`, `target_project_id`, `iid`, `source_branch`, `target_branch`, `draft` (`work_in_progress` is deprecated), `labels` and `last_commit.id`.
- **Timestamps** in payloads changed in 19.0 from `2016-08-12 15:23:28 UTC` to ISO 8601 with milliseconds.
- **Delivery:**
  - the timeout is 10 s on GitLab.com and `gitlab_rails['webhook_timeout']` on self-managed instances;
  - four failures in a row disable a hook for a minute, then longer, up to 24 h;
  - 40 failures in a row disable it for good;
  - a successful test request re-enables it.
- **Local URLs:** webhooks to the local network need the `allow_local_requests_from_web_hooks_and_services` application setting. Application settings are cached for 60 s.

**REST API**
- `POST /projects/:id/statuses/:sha`:
  - `state` is `pending`, `running`, `success`, `failed`, `canceled` or `skipped`;
  - other fields are `name` (or `context`), `target_url`, `description` and `ref`, each at most 255 characters, plus `pipeline_id` and `coverage`;
  - returns 201, or 409 while an update for the SHA and ref is in progress (retry), or 422 when a pipeline's job limit is exceeded;
  - it "adds or updates" a status, without saying how a repeated name is keyed.
- External status checks (`/external_status_checks`) are Ultimate-only and are for merge checks, not commit results.
- **Git over HTTPS:** any non-empty username with a token. Scopes: `api` for statuses, `read_repository` to clone, `write_repository` to push.
- `refs/merge-requests/<iid>/head` is fetchable, and is deleted 14 days after the merge request is closed or merged.
- `GET /version` (Metadata API) and `GET /user`.
- **Admin:**
  - `POST /users` and `POST /users/:id/personal_access_tokens`;
  - `PUT /application/settings`;
  - `POST /projects/:id/hooks` takes `token` and `signing_token` (`whsec_<base64 32 bytes>`), and is rate-limited to 5 per minute per user per project;
  - `POST /projects/:id/fork` is asynchronous (poll `import_status`).

**Docker**
- The image is `gitlab/gitlab-ce:19.6.2-ce.0` (the patch release of 2026-11-25).
- Configuration goes in `GITLAB_OMNIBUS_CONFIG`, which takes any `gitlab.rb` setting, separated by semicolons.
- The root password comes from `gitlab_rails['initial_root_password']`. There is no environment variable for a root token: the documented way is `gitlab-rails runner` with `personal_access_tokens.create` and `set_token`.
- Health checks: `/-/health`, `/-/readiness` and `/-/liveness`.
- The memory-constrained guide (2 GB RAM + 1 GB swap, 2.5 GB better) sets:
  - `puma['worker_processes'] = 0`;
  - `sidekiq['concurrency'] = 10` (5 or 10);
  - `prometheus_monitoring['enable'] = false`, plus disabling alertmanager, the exporters and KAS;
  - `MALLOC_CONF` decay settings;
  - Gitaly `GITALY_COMMAND_SPAWN_MAX_PARALLEL=2`.

## Sources

- uv: [CONTRIBUTING.md](https://github.com/astral-sh/uv/blob/main/CONTRIBUTING.md), [.config/nextest.toml](https://github.com/astral-sh/uv/blob/main/.config/nextest.toml), [crates/uv-test](https://github.com/astral-sh/uv/blob/main/crates/uv-test/src/lib.rs), [ci.yml](https://github.com/astral-sh/uv/blob/main/.github/workflows/ci.yml), [plan.yml](https://github.com/astral-sh/uv/blob/main/.github/workflows/plan.yml), [test.yml](https://github.com/astral-sh/uv/blob/main/.github/workflows/test.yml), [test-ecosystem.yml](https://github.com/astral-sh/uv/blob/main/.github/workflows/test-ecosystem.yml)
- nextest: [retries](https://nexte.st/docs/features/retries/), [setup scripts](https://nexte.st/docs/configuration/setup-scripts/), [test groups](https://nexte.st/docs/configuration/test-groups/), [per-test overrides](https://nexte.st/docs/configuration/per-test-overrides/), [partitioning](https://nexte.st/docs/ci-features/partitioning/), [archiving](https://nexte.st/docs/ci-features/archiving/), [rerun](https://nexte.st/docs/features/record-replay-rerun/rerun/), [changelog](https://nexte.st/CHANGELOG)
- cargo: [writing tests](https://doc.crates.io/contrib/tests/writing.html), [running tests](https://doc.crates.io/contrib/tests/running.html)
- Buildkite: [Test Engine](https://buildkite.com/docs/test-engine), [reducing flaky tests](https://buildkite.com/docs/pipelines/reduce-flaky-tests)
- Woodpecker: [server/forge](https://github.com/woodpecker-ci/woodpecker/tree/main/server/forge), [gitlab_test.go](https://github.com/woodpecker-ci/woodpecker/blob/main/server/forge/gitlab/gitlab_test.go)
- python-gitlab: [tests/functional/conftest.py](https://github.com/python-gitlab/python-gitlab/blob/main/tests/functional/conftest.py)
- Deterministic simulation: [S2, DST for async Rust](https://s2.dev/blog/dst), [turmoil](https://github.com/tokio-rs/turmoil), [madsim](https://docs.rs/madsim)
- GitLab: [webhooks](https://docs.gitlab.com/user/project/integrations/webhooks/), [webhook events](https://docs.gitlab.com/user/project/integrations/webhook_events/), [commit statuses](https://docs.gitlab.com/api/commits/), [project webhooks API](https://docs.gitlab.com/api/project_webhooks/), [user tokens](https://docs.gitlab.com/api/user_tokens/), [settings API](https://docs.gitlab.com/api/settings/), [MR head ref](https://docs.gitlab.com/user/project/merge_requests/merge_request_troubleshooting/), [token scopes](https://docs.gitlab.com/security/tokens/access_token_scopes/), [Docker install](https://docs.gitlab.com/install/docker/installation/), [memory-constrained](https://docs.gitlab.com/omnibus/settings/memory_constrained_envs/), [health checks](https://docs.gitlab.com/administration/monitoring/health_check/), [instance limits](https://docs.gitlab.com/administration/instance_limits/), [patch releases](https://docs.gitlab.com/releases/patches/)
- Forgejo: [API versions](https://forgejo.org/docs/latest/user/api/versions/)
