# Built-in values for pipelines: what other CI tools give you, and what Kiln takes

Research, 2026-11-23: which values CI tools work out for you (branch, tag, short SHA, the default branch, changed paths, versions), how they document them without overwhelming people, and how Kiln should build its own. The event schema is in [`proto/kiln/v1/event.proto`](../../proto/kiln/v1/event.proto). CEL is described in [ADR-0002](../adr/0002-cel-expressions.md) and [pipeline-format.md](../pipeline-format.md).

## The problem

Kiln's own `.kiln/pipeline.yaml` writes things by hand that nearly every pipeline needs:

```yaml
vars:
  is_release: event.type == "tag" && event.tag.startsWith("v")    # also matches v1.2.0-rc.1 and vfoo
  version: 'vars.is_release ? event.tag.substring(1) : "0.0.0-" + event.sha.substring(0, 7)'
  protos_changed: event.changed_files.exists(f, f.startsWith("proto/") || f == "buf.yaml")
```

It also passes `BASE: ${{ event.pull_request.base_branch }}` into two steps by hand. Each new pipeline repeats these lines, and often gets them a bit wrong.

## What other tools provide

| | Branch/tag/SHA ready to use | Is this the default branch | Path filter per job | Parses versions | Built-in env vars |
|---|---|---|---|---|---|
| GitHub Actions | `github.ref_name`, `ref_type`, `base_ref`, `head_ref` | No: `github.ref == format('refs/heads/{0}', github.event.repository.default_branch)` | Only on the trigger (`on.push.paths`); per job needs `dorny/paths-filter` | No | `GITHUB_*`, `CI=true` |
| GitLab CI | `CI_COMMIT_TAG`, `CI_COMMIT_BRANCH`, `CI_COMMIT_SHORT_SHA`, `CI_PIPELINE_SOURCE` | `CI_DEFAULT_BRANCH` | `rules: changes:` with globs | No, regex | Large `CI_*` set |
| Buildkite | `build.tag`, `build.branch` | `pipeline.default_branch` | `if_changed` with globs | No, regex | `BUILDKITE_*` |
| Woodpecker | `CI_COMMIT_*` | `CI_REPO_DEFAULT_BRANCH` | `when: path:` with globs | No | `CI_*` |
| CircleCI | `pipeline.git.tag`/`branch` | No | path-filtering orb | No, regex | `CIRCLE_*` |
| Kubernetes CEL | (not CI) | | | `semver()` library, Kubernetes 1.34+ | |

The ready-made branch/tag/SHA values, the default branch and per-job path globs are common. No CI tool parses versions; versioning is left to separate tools (semantic-release, GoReleaser, GitVersion). Kubernetes' CEL semver library is the nearest precedent: `isSemver()` is strict by default (`v1.0.0` is false) and has a lenient mode that accepts a `v`, partial versions and leading zeros.

## How they document it

- **GitHub** has two pages: contexts (`github.ref`, usable in expressions anywhere) and default env vars (`GITHUB_REF`, only on the runner). Each env var is mapped to its context. `GITHUB_*` and `RUNNER_*` can't be overwritten; an attempt is silently ignored. ([variables reference](https://docs.github.com/actions/reference/variables-reference))
- **GitLab** has one table of about 150 variables, with an availability column: *pre-pipeline* (usable in `rules`), *pipeline*, and *job-only*. The column is useful; the size is the warning. ([predefined variables](https://docs.gitlab.com/ci/variables/predefined_variables))
- **Kubernetes** groups CEL functions into libraries and marks each with the version it arrived in. ([CEL in Kubernetes](https://www.kubernetes.io/docs/content/reference/using-api/cel))
- **Earthly** built-in args must be declared before use (`ARG EARTHLY_GIT_SHORT_HASH`) and can't be overridden. ([builtin args](https://docs.earthly.dev/docs/earthfile/builtin-args))

## Path filters when the changes are unknown

- **Woodpecker:** `when: path:` has include/exclude globs. `on_empty` gives the result when there are no changed files (tags, empty commits). It defaults to true. ([workflow syntax](https://woodpecker-ci.org/docs/usage/workflow-syntax))
- **Buildkite:** `if_changed` takes globs, and since agent 3.109 lists with include/exclude. Combined with `if:`, both must hold. ([if_changed](https://buildkite.com/docs/pipelines/configure/dynamic-pipelines/if-changed))
- **GitLab:** `rules: changes` was always true for new branches and tags. After [complaints](https://gitlab.com/gitlab-org/gitlab/-/issues/11427), `compare_to` was added so a branch can be diffed against a chosen ref. ([job rules](https://docs.gitlab.com/ci/jobs/job_rules/))

## What Kiln takes

**Facts are built in; policy is not.** Values worked out from the event, with no opinion involved, become typed event fields. What counts as a release, or how a dev build is versioned, stays in the pipeline (or in a vars preset later, with components).

**Decided (2026-11-23):**
- **Kiln's own variables are reserved by exact name**, not the whole `KILN_*` prefix. Setting `KILN`, `KILN_SHA`, `KILN_BRANCH` or another variable Kiln sets fails `kiln plan`; GitHub silently ignores such an attempt. Other `KILN_*` names stay free, because Kiln's own CLI is configured through them (`KILN_SERVER`, `KILN_TOKEN`) and a job calling `kiln` must be able to set them. GitHub (`GITHUB_TOKEN` in `env:` for `gh`), Buildkite (a list of protected variables; the agent reads `BUILDKITE_AGENT_*`) and Earthly also protect exact names. GitLab protects none. The cost: a built-in added later can clash with a pipeline's variable, which then fails at `kiln plan` with a clear message.
- **`event.semver` accepts a prefix.** The rule: an optional prefix ending in `/` or `@`, an optional `v`, then strict semver (`MAJOR.MINOR.PATCH`, optional `-prerelease` and `+build`). `api/v1.2.3` gives `prefix` `"api/"`; `@scope/pkg@1.2.3` gives `"@scope/pkg@"`. Partial versions (`v1`, `v1.2`) don't parse: these are usually moving alias tags pushed after a release, and matching them would run the release twice. CalVer gets no special handling: `2026.11.23` happens to be valid semver and parses, `2026.01.05` (leading zeros) and `24.04` don't. A CalVer field could come later.
- **`changed()` is true when Kiln doesn't know what changed** (manual runs, new branches, `kiln run`), like Woodpecker's `on_empty` default. Skipping a step that should have run is the worse mistake.

**Proposed, and built 2026-11-23** (`proto/kiln/v1/event.proto`, `kiln-cel`, getting-started.md's "Common conditions" and "Values Kiln gives you"):
- Event fields: `short_sha`, `is_default_branch`, and `semver` (`prefix`, `major`, `minor`, `patch`, `prerelease`, `build`, `version`).
- A `changed(globs...)` CEL function, with the same glob rules as cache `inputs`. A `compare_to` equivalent is a likely follow-up request.
- Env vars in every step: `KILN_BRANCH`, `KILN_TAG` and `KILN_BASE_BRANCH`, next to the existing `CI`, `KILN`, `KILN_SHA`, `KILN_REF`, `KILN_EVENT`, `KILN_RUN_ID`, `KILN_RUN_ATTEMPT`, `KILN_JOB` and `KILN_WORKSPACE`.

**Implementation:**
- **Add fields, avoid functions.** Kiln type-checks CEL with cel-go in the `celcheck` wasm module and evaluates it with the Rust `cel` crate. Every custom function has to be written in both and behave the same. A field only touches the proto. So `semver` is a field the server computes from the tag, not a `semver()` function as in Kubernetes.
- **`changed()` is the one function.** It needs a declaration in `celcheck`, an implementation in `kiln-cel`, and tests that run the same expressions through both.
- **Env vars are copied from the event in one place**, when the job is dispatched. The server and `kiln run` don't each build their own copy.
- **Each field must earn its place.** Event field names are a public API. An addition needs a pattern seen repeated in real pipelines, not one we guess people want.

**Documentation:**
- **Generate the reference from `event.proto`** comments, with a test that the docs table matches the proto. Not built: the table in getting-started.md is written by hand.
- **One table**, with a column for where each value works: in `if:` and `vars` when the pipeline compiles, or in a step's environment at runtime. Each row lists the event field, its env var and an example value.
- **Teach by task.** `getting-started.md` gets a short "common conditions" section (releases, the main branch, changed paths). The reference stays separate.
- **Show the values.** `kiln plan` could print the event for a given ref (for example `kiln plan --tag v1.2.0-rc.1`), with derived fields filled in. Not built.
