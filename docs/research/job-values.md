# Values between jobs: prior art, pain points and patterns

Research for the typed job outputs phase, the last phase of the pipeline-engine track (ARCHITECTURE.md, milestones), 2026-11-25. Pipelines can pass only files between jobs today: `outputs:` copies paths into the jobs that directly `needs` them (execution.md, section 5). "Typed step and job outputs" were "still to design" (pipeline-format.md, open question 9). **Every question below was decided on 2026-11-25 and built the same day: the design as built is [pipeline-format.md](../design/pipeline-format.md), section 15.** The "today" parts describe Kiln before that phase.

"Value" in this document means a small typed datum a job produces (a version, a flag, a list of targets), as opposed to the files `outputs:` passes today. Decided (Q1): values take the key `outputs:`, and today's file `outputs:` is renamed `files:`.

## What Kiln has today

- `jobs.<name>` in CEL is a `kiln.v1.JobResult` with one field, `result`, and only in jobs that list `<name>` in `needs`. Vars can't read `jobs`.
- `decide_job` (`kiln-pipeline/src/decide.rs`) evaluates a job's `if:` with the results of its needs. It runs in the engine locally and in `advance` on the server (`kiln-server/src/advance.rs`; `scheduler::advance` when this was written), so a value read in a job's `if:` must be in the server's database before the job is decided.
- The runner gets `job_results` in its `JobAssignment` for the job's own expressions (`env:`, step `if:`), and sends `JobOutputs` (file archives) in `CompleteJob`.
- Steps have an optional `name:` but no `id`. There's no `steps.*` context, so steps can't read each other's values either.
- Expression values reach scripts only through `env:` (pipeline-format.md, section 3).
- The step cache skips a step and restores its declared output files. A value a skipped step would have written has to be restored too.

## How others do it

| | How a step writes | Declared? | Types | Readable in conditions? | Matrix | Size |
|---|---|---|---|---|---|---|
| **GitHub Actions** | `echo "k=v" >> "$GITHUB_OUTPUT"`; multi-line values need a heredoc delimiter | the job maps step outputs: `outputs: {v: ${{ steps.x.outputs.v }}}` | strings only; `fromJSON()` for anything else | yes: `needs.build.outputs.v` in job `if:` | instances' outputs are combined; the same name from two instances: the last to finish wins | 1 MB per job, 50 MB per run |
| **GitLab** | `echo "K=v" >> build.env` + `artifacts: reports: dotenv: build.env` | no | strings, one line each, no quotes | **no**: not in `rules:` (evaluated when the pipeline is created); scripts, downstream pipelines and environment URLs only | the last value wins | 5 KB per file, 20 variables (self-managed default) |
| **Azure Pipelines** | `echo "##vso[task.setvariable variable=v;isOutput=true]x"` | no | strings | yes: `dependencies.A.outputs['step.v']` in `condition:`; a different syntax across stages and for deployment jobs | per instance: `outputs['instance.step.v']` | — |
| **Buildkite** | `buildkite-agent meta-data set k v` | no | strings | **no**: `if:` is evaluated at upload; the workaround is a step that reads the value and uploads more steps | one build-wide store; last write wins, values can't be deleted | 100 KB per value; over 1 KB "discouraged" |
| **Bitbucket** | step `output-variables: [V]`, then `echo "V=x" >> $BITBUCKET_PIPELINES_VARIABLES_PATH` | yes, names | strings | — | — | — |
| **Tekton** | write a file at `$(results.<name>.path)` | yes, in the task's `results:` | `string`, `array`, `object` with typed `properties` | yes: `when:` expressions; also `$(tasks.x.results.y)` in params | `matrix` fan-out from an array result; results of matrixed tasks are collected into arrays | 4 KB per step by default (the container termination message); sidecar logs raise it to ~1.5 MB |
| **Argo Workflows** | a file named by `valueFrom.path`, or stdout as `outputs.result` | yes, `outputs.parameters` | strings, JSON parsed by expressions | yes: `when:`; `withParam` fans out over a JSON list | — | stdout result 256 KB; the whole workflow object must fit etcd's ~1 MB |
| **Jenkins** | a Groovy variable | no | Groovy | yes, it's a program | — | — |
| **CircleCI, Drone, Woodpecker** | no value outputs: files in the workspace, sourced by later steps | — | — | no | — | — |
| **Dagger** | a function's return value | yes, in code | the SDK language's types | yes, it's code | — | — |

Sources: [GitHub: passing job outputs](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/pass-job-outputs), [GitHub workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax), [GitHub expressions](https://docs.github.com/en/actions/reference/workflows-and-actions/expressions), [GitLab dotenv variables](https://docs.gitlab.com/ci/variables/dotenv_variables/), [GitLab issue 235812](https://gitlab.com/gitlab-org/gitlab/-/issues/235812), [Azure set variables in scripts](https://learn.microsoft.com/en-us/azure/devops/pipelines/process/set-variables-scripts), [Azure conditions](https://learn.microsoft.com/en-us/azure/devops/pipelines/process/conditions), [Buildkite meta-data](https://buildkite.com/docs/agent/cli-meta-data), [Buildkite forum on conditionals](https://forum.buildkite.community/t/custom-variable-to-decide-next-step-execution/2341), [Bitbucket variable sharing](https://support.atlassian.com/bitbucket-cloud/docs/variable-sharing/), [Tekton TEP-0076](https://github.com/tektoncd/community/blob/main/teps/0076-array-result-types.md), [Tekton result limits](https://docs.alauda.io/alauda-devops-pipelines/4.6/pipelines/trouble_shooting/result-limit-exceeded.html), [Argo output parameters](https://argo-workflows.readthedocs.io/en/release-3.5/walk-through/output-parameters/), [Argo large workflows](https://github.com/argoproj/argo-workflows/blob/master/docs/offloading-large-workflows.md), [Woodpecker discussion 4246](https://github.com/woodpecker-ci/woodpecker/discussions/4246).

## Pain points

1. **Everything is a string.** GitHub outputs are strings, so `needs.x.outputs.flag == true` compares `"true"` with a boolean and coerces both to numbers (`NaN` against `1`): false, silently. The fix is `fromJSON()` everywhere. JSON in a string is also how lists reach a matrix.
2. **Typos read as empty.** `needs.build.outputs.verison` is an empty string in GitHub, not an error. A job that should have run is skipped and nobody notices. Nothing checks names before the run.
3. **Values that never arrive.** GitHub drops an output it thinks contains a secret, with only a log warning (`Skip output 'x' since it may contain secret`). AWS account IDs and registry user names are common victims ([discussion 37942](https://github.com/orgs/community/discussions/37942), [amazon-ecr-login 546](https://github.com/aws-actions/amazon-ecr-login/issues/546)). The next job reads an empty string.
4. **Injection through the output file.** `$GITHUB_OUTPUT` is a line format. A multi-line value written with a fixed `EOF` delimiter can be ended early by its own content, and the lines after it become forged outputs ([run-gemini-cli 526](https://github.com/google-github-actions/run-gemini-cli/issues/526)). GitHub's docs ask for a random delimiter; most workflows don't use one. GitLab refuses multi-line values altogether.
5. **Matrix outputs are a race.** In GitHub, instances writing the same name overwrite each other in finishing order. Collecting a value per instance needs one name per instance or artifacts.
6. **Conditions can't read them.** GitLab's `rules:` and Buildkite's `if:` are evaluated before any job runs, so values can't decide whether a job runs. Both send users to dynamic child pipelines. Azure and GitHub can, and that's most of why people use them.
7. **Two levels of plumbing.** GitHub needs a step `id`, a write to `$GITHUB_OUTPUT`, a job-level `outputs:` map, then `needs.x.outputs.y`. Forgetting the job-level map gives an empty string (pain point 2).
8. **Hard limits found late.** Tekton's 4 KB default fails a task at run time with "termination message is above max allowed size"; Argo truncates stdout to the last 256 KB.

## What this means for Kiln

Kiln already has the pieces that fix most of these: CEL type-checks names and types when the pipeline compiles (pain points 1, 2, 7), job `if:` is decided by the engine after needs end (6), and the files-between-jobs rules already turn same-path conflicts into `output_conflict` (5).

The design questions, each with a recommendation:

**Q1. The key. Decided 2026-11-25: `outputs:` for values, `files:` for files.** Others: GitHub has `outputs:` (values) and artifacts (files), GitLab `artifacts:` and dotenv reports, Tekton `results:` and workspaces, Argo `outputs.parameters` and `outputs.artifacts`, Bitbucket `output-variables:` and `artifacts:`. Considered: `values:` next to file `outputs:` (no rename, but the words don't say files vs data), and Argo's nesting (`outputs: {files, values}`). Chosen: rename file `outputs:` to `files:` and give `outputs:` to values, as GitHub users expect. `artifacts:` was passed over for files because it suggests downloads, which the undesigned `Artifact` entity is for. There are no released users, so the rename is cheap now. Values are read as `jobs.<job>.outputs.<name>` and written to `$KILN_OUTPUTS/<name>`.

**Q2. Declared on the step or the job. Decided 2026-11-25: on the step.** GitHub writes on the step and maps on the job, twice. Tekton and Bitbucket declare once. The step cache decides it for Kiln: a cache hit skips the step and must restore what it wrote, so the cache entry has to know which values belong to the step. Recommendation: declare on the step, like `files:`, with its type; names are unique within the job; other jobs read them as `jobs.<job>.outputs.<name>`, with no job-level map.

```yaml
jobs:
  plan:
    steps:
      - run: ./scripts/version.sh > "$KILN_OUTPUTS/version"
        outputs: { version: string }
      - run: echo true > "$KILN_OUTPUTS/publish"
        outputs: { publish: bool }
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish
    env:
      VERSION: ${{ jobs.plan.outputs.version }}
    steps: [{run: ./release.sh "$VERSION"}]
```

**Q3. How a step writes. Decided 2026-11-25: one file per value.** Options: a line file like `$GITHUB_OUTPUT` (pain point 4), one file per value in a directory like Tekton's `$(results.x.path)`, or one JSON document. Recommendation: one file per value, `$KILN_OUTPUTS/<name>`. No delimiters, so no injection; multi-line strings just work; a typed value is parsed from the file (`true`/`false`, an integer, JSON for lists). A declared value the step doesn't write fails the job, as a missing `files:` path does.

**Q4. Types. Decided 2026-11-25: `string`, `bool`, `int`, `list(string)`; a string loses its trailing newlines, a list is a JSON array.** CEL has `string`, `bool`, `int`, `double`, lists and maps. GitLab inputs have `string`, `number`, `boolean`, `array`; Tekton has `string`, `array`, `object`. The same vocabulary should serve typed inputs for manual, API and schedule runs (scheduling.md, "Later: inputs"). Recommendation: `string`, `bool`, `int`, `list(string)` now, written in CEL's own type syntax; `map(string, string)` and lists of maps when dynamic matrices need them (KIL-36).

**Q5. Where they can be read. Decided 2026-11-25: as recommended.** In the jobs that directly `needs` the producer, like files and `jobs.<name>.result`: the job's `if:`, `env:`, `image:`, and steps' `if:` and `env:`. Not in `runs-on` or `concurrency.group` (chosen when the run is planned), and not in vars. A matrix built from a value is KIL-36, not this phase. Within a job, a later step reading an earlier step's value (GitHub's `steps.x.outputs.y`) needs step ids; recommendation: not in this phase, since a later step can read the file itself.

**Q6. A producer that didn't succeed. Decided 2026-11-25: an evaluation error.** GitHub reads empty strings; Argo uses a declared default. A skipped or failed job has no values. Recommendation: reading a value of a job that didn't succeed is an evaluation error, which fails the reading job with reason `expression`, unless guarded (`jobs.plan.result == "success" && jobs.plan.outputs.publish`). An optional `default:` per value can come later if this is noisy.

**Q7. Matrices. Decided 2026-11-25: same value or `output_conflict`.** Recommendation: the files rule, applied to values: every instance must write the same value or none (the same value from several is fine, different ones fail the needing job with `output_conflict`). Reading one value per instance waits for needing a single instance (KIL-38).

**Q8. Size and storage. Decided 2026-11-25: 16 KiB per output, 64 KiB per job, in a table of their own.** Others range from Tekton's 4 KB default and GitLab's 5 KB per file to Buildkite's 100 KB per value (over 1 KB "discouraged", artifacts recommended) and GitHub's 1 MB per job. 16 KiB holds about 240 SHA-256 digests, 1,150 target names, 450 matrix entries or 2,700 words of English; what doesn't fit (changelogs, reports) belongs in `files:`. Outputs travel in every `JobAssignment` that needs them, and tonic's default message limit is 4 MiB, so 1 MiB per job (the first proposal) would break a job that needs a handful of others. The runner checks the limits when the step ends: the step fails, naming the output, the limit, and `files:` as the way out. On the server they are rows of `job_output_values (org_id, job_id, name, value jsonb)`, written in `CompleteJob`'s transaction and cascaded with the job; not a column on the hot `jobs` row, and not object storage, since the scheduler reads them to decide `if:`. Only the names a job's expressions reference (known at compile time) are sent to it. Locally they are kept in `<run dir>/outputs/<job>/`, one file per value as the steps wrote them.

**Q9. Secrets. Decided and built with secrets (S4, 2026-11-27).** GitHub's silent drop is the worst behaviour on the table. Values are never secret: a value that contains a granted secret fails the step with `bad_output`, loudly, instead of being dropped.

**Q10. Where they show up. Built 2026-11-25.** The REST API's run and job endpoints and `kiln view` list each job's values; `kiln run` prints them in the run summary and writes `<dir>/<job>.outputs.json` next to each job's files with `--files <dir>`. Values are part of the step cache entry and restored on a hit.

## Not in this phase

- Matrices from a value (KIL-36), needing one matrix instance (KIL-38).
- Step-to-step values in one job (`steps.<id>`), and the job environment interface (`PATH`, env vars for later steps; pipeline-format.md, open question 7).
- Typed inputs for manual, API and schedule runs: they should reuse Q4's types, and can follow straight after.
- Values across pipelines or projects (Vite's cross-repo builds).
