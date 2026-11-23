# Named API events: GitHub's repository_dispatch, and how Kiln does better

Research, 2026-11-23: what goes wrong with GitHub's `repository_dispatch` and `workflow_dispatch`, and what Kiln's `api` trigger ([scheduling.md](../design/scheduling.md), section 1) should do differently. Nothing here is decided. It feeds the scheduling work.

## The idea

A pipeline declares named events that a script or another system can send, each with typed inputs:

```yaml
on:
  api:
    deploy-requested:
      inputs: [env, version]
    cache-purge: {}

inputs:
  env:     { type: string, enum: [staging, prod] }
  version: { type: string }

jobs:
  deploy:
    if: event.type == "api" && event.name == "deploy-requested"
    env:
      DEPLOY_ENV: ${{ inputs.env }}
      VERSION: ${{ inputs.version }}
    steps:
      - run: ./deploy.sh "$DEPLOY_ENV" "$VERSION"
```

`event.type` stays a fixed list (`push`, `pull_request`, `tag`, `manual`, `schedule`, `api`); custom names go in `event.name`.

Out of scope: webhooks from any service mapped into events (Tekton Triggers, Argo Events). That is an event bus; later, components could adapt such webhooks into named events. User-defined names for existing events (`release` = a semver tag) are what `vars` are for.

## GitHub's problems, and what Kiln does instead

| # | GitHub | Kiln |
|---|---|---|
| 1 | **Untyped payload.** `client_payload` is any JSON object, at most 10 top-level keys and about 64 KB. A missing or misspelled field is an empty value at runtime. | Inputs are declared with types. The API rejects a bad payload with field errors before a run exists. CEL using them is type-checked when the pipeline compiles. |
| 2 | **Unchecked event names.** `event_type` is any string up to 100 characters. Without `types:`, every dispatch runs the workflow; a typo in `types:` means it never runs, silently. | Names are declared under `on.api`. Sending an undeclared name is an error listing the declared ones. `event.name == "..."` is checked against them at compile time. |
| 3 | **Default branch only.** The workflow file must be on the default branch, and the API refuses a `branch` key. Changes can't be tried on a branch before merging. (`workflow_dispatch` takes a `ref`.) | **Open:** accept an optional `ref`, and read the pipeline from that commit. Default: the default branch. Who may pass a `ref` is a permissions question. |
| 4 | **No run ID.** The endpoint returns `204`; callers list recent runs and guess, which races. `workflow_dispatch` gained an opt-in `return_run_details` in February 2026; `repository_dispatch` has nothing. | **Open:** return `201` with the run ID and URL by default. Accept an idempotency key, so a retried request doesn't start a second run. `kiln trigger --wait` follows the run. |
| 5 | **Coarse permissions.** A classic token needs the `repo` scope (full write) to send an event. No token can be limited to one event or one workflow. | **Open:** trigger tokens scoped to a pipeline and a set of event names, alongside the existing token kinds ([ADR-0013](../adr/0013-runner-identity-and-job-tokens.md)). |
| 6 | **Two overlapping features.** `repository_dispatch` and `workflow_dispatch` differ in payload (`client_payload` vs `inputs`), limits (10 vs 25 keys), branch rules and response. Third-party actions exist to unify them. | One mechanism: `manual`, `api` and `schedule` share one input schema (scheduling.md). |
| 7 | **The same value has two types.** A boolean input is a string in `github.event.inputs` and a boolean in `inputs`; lint rules exist to catch it. | One typed `inputs` variable, no string copy. |
| 8 | **Script injection.** Payload values pasted into `run:` with `${{ }}` let anyone who can send an event run shell commands. | Already handled: `${{ }}` isn't allowed in `run:` text; values reach steps through `env:` ([pipeline-format.md](../design/pipeline-format.md)). |
| 9 | **Unclear origin.** Dispatched runs show as "manually triggered" by whoever owns the token. | `event.actor` is the token's identity, a person or a pipeline's service account. The run stores its inputs, and the UI shows both. |
| 10 | **Risky chains.** `GITHUB_TOKEN` can send dispatch events (the one exception to "no runs from `GITHUB_TOKEN`"), so loops are possible. `workflow_run` chains stop at 3 levels, and the triggered workflow gets secrets and write tokens even when the one before didn't. | **For later**, with "pipeline A finished, start B": a run started by another run records its parent, has a depth limit, and gets no more permissions than its own trigger grants. |

## Sources

- [GitHub: events that trigger workflows](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows)
- [REST: create a repository dispatch event](https://docs.github.com/en/rest/repos/repos#create-a-repository-dispatch-event)
- [REST: create a workflow dispatch event](https://docs.github.com/en/rest/actions/workflows#create-a-workflow-dispatch-event)
- [Changelog: workflow dispatch API returns run IDs (2026-02-19)](https://github.blog/changelog/2026-02-19-workflow-dispatch-api-now-returns-run-ids)
- [Changelog: 25 workflow_dispatch inputs (2025-12-04)](https://github.blog/changelog/2025-12-04-actions-workflow-dispatch-workflows-now-support-25-inputs/)
- [Changelog: inputs unified across manual and reusable workflows](https://github.blog/changelog/2022-06-10-github-actions-inputs-unified-across-manual-and-reusable-workflows)
- [Community: dispatch to a non-default branch](https://github.community/t/how-to-trigger-repository-dispatch-event-for-non-default-branch/14470)
- [Community: the dispatch API should return the run ID](https://github.com/orgs/community/discussions/25940)
- [peter-evans/repository-dispatch README](https://github.com/peter-evans/repository-dispatch/blob/v2.1.0/README.md)
- [GitHub Security Lab: untrusted input](https://securitylab.github.com/research/github-actions-untrusted-input)
- [Lint rule: prefer the inputs context](https://nick2bad4u.github.io/eslint-plugin-github-actions-2/docs/rules/prefer-inputs-context)
