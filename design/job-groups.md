# Job Groups

How a pipeline is split over several files. `.hod/pipeline.yaml` keeps the wiring: which events start a run, and the `if:` and `needs:` between groups. Files under `.hod/jobs/` hold the jobs. Decided 2026-12-02, revised the same day after a review against the code ([ADR-0022](adr/0022-job-groups.md)); **not built**.

---

## Summary

1. **A pipeline job with `from:` is a group:** its jobs come from one file, or from a list of files.
2. **A group file has one key, `jobs:`**, the same shape as `pipeline.yaml` and `component.yaml`.
3. **Jobs are always named `<group>/<job>`**, even when there's only one. Templates change to the same rule.
4. **The group entry sets only `from`, `needs`, `if` and `matrix`.** Its `needs:` and `if:` apply to every job in it.
5. **A group is your own pipeline, not a function.** It takes no inputs and sees `event`, `vars` and the outputs of what it needs. Anything that wants arguments is a component.
6. **One run, one graph.** Groups don't add separate pipelines or triggers per file.

---

## 1. Why

Today the only way to split `.hod/pipeline.yaml` is to turn parts of it into template components. That's the wrong tool. A component is a function: typed inputs, a `component.yaml`, maybe published and versioned. Most of what people split out is called once, needs no arguments, and belongs to the repository.

Real pipelines show both kinds. These counts come from parsing every workflow of eight projects on 2026-12-02 (shallow clones: uv `58b25cf`, FastAPI `05e6df7`, Vite `e16ca5a`, tokio `d64421a`, deno `53275e0`, next.js `e90d2c0d`, grafana `d91ef9e`, pytorch `c9eda4e`):

| Project | Workflow files | Jobs | Reusable workflows | Calls to them | What the split files are |
|---|---|---|---|---|---|
| uv | 47 | 220 | 33 | 39; 31 of 35 targets called once | **Pieces of one pipeline.** `ci.yml` holds `needs: plan` and `if: needs.plan.outputs.x == 'true'` for about 40 jobs; the files hold 1 to 27 jobs each, with 21 inner `needs` and 24 inner `if` |
| pytorch | 163 | 591 | 42 | 450; `_linux-build.yml` ×119 | **Functions:** inputs such as `build-environment`, `docker-image-name`, `test-matrix` |
| next.js | 29 | 98 | 4 | 46; `build_reusable.yml` ×41 | **Functions**, with scripts passed as inputs |
| grafana | 105 | 228 | 16 | 32 | Separate workflows per purpose; 58 job `if`s on the event name or ref |
| tokio, deno, FastAPI, Vite | 7–22 | 20–57 | 0–1 | about 0 | One large `ci.yml` and small side workflows |

What this tells us:

- **People already split a pipeline into pieces that are called once.** uv does it on GitHub with reusable workflows.
- **On GitHub, splitting means passing values by hand.** A called workflow can't see the caller's jobs or event. uv's most common inputs are plumbing: `plan` (another job's outputs, ×8), `sha`, `head-sha`, `base-ref`, `save-rust-cache`. In one Hod graph a group reads `jobs.plan.outputs` and `event` directly, so these inputs aren't needed.
- **The split files hold groups of jobs with their own wiring.** A file with one job and no `needs` or `if` wouldn't fit uv: all ~150 inner jobs' wiring would move back into one file.
- **Functions are a separate case.** pytorch and next.js call one file many times with arguments. That's what template components are for, and they exist.

## 2. Prior art

| Tool | How a pipeline is split | Cost |
|---|---|---|
| GitHub Actions | Many workflow files, each its own run. Reusable workflows (`jobs.x.uses: ./.github/workflows/y.yml`) with `inputs`; composite actions for steps | Called files see nothing of the caller, so every value is passed in. Workflows can't `needs:` each other; `workflow_run` chains them loosely (next.js ×5, pytorch ×6, FastAPI ×2) |
| GitLab CI | `include:` merges other files' YAML into one pipeline (local, project, remote, template), with wildcards for local files; `extends:` and `!reference` reuse keys | Text merging: keys from several files combine and override, so the final pipeline is hard to see |
| Azure Pipelines | `- template: jobs/build.yml` with typed `parameters` | Every split is a template with parameters |
| CircleCI | `jobs:` holds bodies; `workflows:` wires them with `requires:` and branch and tag `filters:`, all in one file | A job with a tag filter doesn't run unless every job it requires has one too |
| Tekton | A `Pipeline` sets order and conditions (`runAfter`, `when`); `Task`s hold the steps | Verbose: one Kubernetes object each |
| Bitbucket Pipelines | Steps grouped under triggers (`branches:`, `pull-requests:`, `tags:`) | The same steps are copied under each trigger, usually with YAML anchors |

Hod takes the wiring/work split from Tekton and CircleCI, and keeps the whole thing as one graph. It avoids GitLab's text merging, GitHub's passing of values, and CircleCI's tag-filter trap.

## 3. Syntax

```yaml
# .hod/pipeline.yaml: the wiring
version: 0
on: [push, pull_request]
jobs:
  plan:
    steps:
      - id: plan
        run: ./plan.sh
        outputs: { run_checks: bool }
  lint:
    from:
      - ./.hod/jobs/lint-rust.yaml
      - ./.hod/jobs/lint-js.yaml
    needs: [plan]
    if: jobs.plan.outputs.run_checks
  test:
    from: ./.hod/jobs/test.yaml
    if: changed("src/**")
  release:
    from: ./.hod/jobs/release.yaml
    needs: [test]
    if: has(event.semver)
```

```yaml
# .hod/jobs/test.yaml: the work
jobs:
  unit:
    image: rust:1.91
    steps:
      - run: cargo test
  integration:
    needs: [unit]
    steps:
      - run: ./integration.sh
```

The run has the jobs `plan`, `lint/clippy`, `lint/fmt`, `lint/eslint`, `test/unit`, `test/integration`, `release/…`.

## 4. Rules

Rules marked *(proposed)* were suggested while designing and not chosen explicitly. Confirm them before building. The rest were decided with the user on 2026-12-02, including the answers to a review of this design against the code.

### The group entry

- **`from:` takes a path or a list of paths.** All the files' jobs form one group. A path listed twice in one `from:` is an error.
- **Paths** are written from the repository root, start with `./`, and point at a `.yaml` or `.yml` file under **`.hod/jobs/`** (subfolders allowed). Editors can then match the group-file schema by path, as they do for `.github/workflows/`.
  - The check applies to the path as written, and also to where it resolves when it's a symlink. A link out of `.hod/jobs/` is an error.
  - Paths are normalised before they're compared (`./.hod//jobs/a.yaml` is `./.hod/jobs/a.yaml`).
  - A missing file, or a file with no jobs, is an error at the `from:` line.
- **The entry sets only `from`, `needs`, `if` and `matrix`** (`matrix` *(proposed)*). Any other key is an error that names the file to set it in, for example "a group's jobs are set in its files: put `image` on the jobs in ./.hod/jobs/test.yaml". This matters because `from` could be read as "based on, then override" (Docker's `FROM`).
  - `from:` together with `uses:` on one entry is its own error, not "unknown key".
- **`needs:` on the entry** applies to every job in the group. Elsewhere, `needs: [lint]` waits for all of the group's jobs, as for a template or a matrix key.
- **`if:` on the entry** is ANDed into each job's own `if:`.
- **`matrix:` on the entry** applies to each job, and a job in the group with its own `matrix:` is then an error, as with templates.
  - An inner `needs:` waits for **every** instance of the needed job. With `matrix: [{os: linux}, {os: mac}]`, `test/integration (linux)` waits for both `test/unit (linux)` and `test/unit (mac)`. Templates and GitHub do the same. Pairing matching instances could be added later without breaking anyone, since it only lets jobs start earlier (KIL-192).

### One file in several groups

- **A file may be used by several groups**, for example the same lint jobs with different `if:`, `needs:` or `matrix:`. Each group gets its own names (`lint-pr/clippy`, `lint-main/clippy`). Reusing a file unchanged is cheap. Reuse *with arguments* is what components are for.
- The compiler checks the file once and reports an error in it once, naming every group that uses it.

### The group file

- **One top-level key, `jobs:`**, checked strictly. `version`, `on`, `vars`, `concurrency` or anything else at the top is an error. The wrapper leaves room for keys later (a `description:`) without breaking files.
- **Its jobs take every job key**, with two exceptions:
  - no `from:`: groups don't nest;
  - no job-level `uses:` *(proposed)*: a template goes in `pipeline.yaml`, which keeps names one level deep (no `lint/svc/build`). Step components (`uses:` on a step), local or published, are allowed as anywhere else.
- **The same job name in two of a group's files** is an error that names both files.

### Names

- **Always `<group>/<job>`**, even for a group with one job. Adding a second job to a file never renames the first, so its status check (`hod/<job> (<trigger>)`, which branch protection is keyed by) doesn't change.
- On disk `/` becomes `.` (`path_name`, as with templates). In URLs the name is percent-encoded.
- **Templates change to the same rule.** Today a one-job template takes the caller's key ([components.md](components.md), section 9). It will become `<key>/<job>` too, so the two features name jobs alike.

### Short names inside a file

- **Inside a group file, a sibling is named by its short name**, both in `needs: [unit]` and in expressions: `jobs.unit.outputs.x` and `jobs.unit.result` mean `test/unit`. The file then reads the same whatever its group is called, and whichever groups use it.
- **A sibling wins over a top-level job with the same name**, like a local variable over a global one. Needing a top-level job whose name a sibling also has is an error that suggests renaming one of them.
- **Jobs outside the group are named by their full name:** `needs: [plan]`, `needs: [test/unit]` (one job of another group, allowed everywhere), `jobs.plan.outputs.x`, `jobs["test/unit"].result`.
- **Templates get the same short names** for their own jobs. Today a template job can't read a sibling's outputs at all, since it can't know the caller's key. This is a fix, not just a rename.

### What a group's jobs can read

- `event`, `vars`, their own `matrix`, and `jobs.<x>` for each job they need, including through the entry's `needs:`. These reads are type-checked when the pipeline compiles, as everywhere.
- No `inputs.*`. A group takes no arguments: if you want `with:`, write a component.
- Secrets are granted on their own steps or jobs, as in `pipeline.yaml`. There's no mapping, since it's the same repository.

### Origin and diagnostics

- Each job records the file it came from. `hod plan` shows it, and `hod plan --expand` lists each group's files.
- Errors point at `file:line:col` in the group file.

### Fetching

- The server reads the group files at the run's commit, as it reads local components, then the components those files use.
  - Symlinked group files are followed as `hod local run` follows them (`hod_pipeline::files::resolve`).
  - `hod.lock` is fetched whenever any file of the pipeline (`pipeline.yaml`, a group file, a local template) uses a component, not only when `pipeline.yaml` does.
- **Limits** *(proposed)*: at most 64 group files per pipeline, each at most 1 MiB (the pipeline's own limit). Components used in group files count towards the existing `MAX_COMPONENTS` budget together with the pipeline's and templates' own.
- `hod.lock` covers published components used in group files, and `hod component update` finds them, so it doesn't drop their entries.
- `hod local run`, `hod plan` and `hod validate` read the files from disk, through `files::resolve` for symlinks.

### CLI and UI

- **`hod logs --job <group>`** shows every job of the group, each line prefixed with the job's name, as a matrix name shows all its instances.
- **The UI** shows group jobs by their full names (`test/unit`) for now. Collapsing a group into one box in the run graph, as matrix instances are, comes later (KIL-193).

## 5. Groups and components

| | Job group (`from:`) | Step component (`uses:` on a step) | Template (`uses:` on a job) |
|---|---|---|---|
| What it is | A piece of your own pipeline in another file | A function made of steps | A function that makes jobs |
| Where it lives | `.hod/jobs/` in the repository | `.hod/components/` or a registry | `.hod/components/` or a registry |
| Inputs | None | Typed `with:` | Typed `with:`, `steps` inputs, secret mapping |
| What it reads | `event`, `vars`, outputs of the jobs it needs | Its inputs, and `steps.*` of earlier steps of its job | Its inputs, `event`, `vars`, and outputs of the jobs its caller needs |
| Versioned and locked | No, same commit | Published ones, in `hod.lock` | Published ones, in `hod.lock` |

A simple rule for users: if it's part of my pipeline and I want it in its own file, use a group. If I call it with different arguments, or share it across repositories, use a component.

## 6. Rejected

- **Several pipelines per repository, each with its own `on:` and run** (GitHub's model). Jobs in different pipelines can't `needs:` each other, and runs, statuses, schedules, `hod run trigger` and the UI would all need a pipeline name. Not needed for splitting. It can be added later (`.hod/pipelines/*.yaml`) without breaking `.hod/pipeline.yaml`.
- **`on:` on each job.** It overlaps `if:` (`has(event.semver)`, `event.name == "nightly"`), and two ways to write conditions is how GitLab's `rules`/`only`/`except`/`workflow` became hard to follow.
- **Jobs grouped under triggers** (Bitbucket). Jobs that several triggers share get copied, and a release can't `needs:` a test in another trigger group.
- **Splitting with template components.** Single-use templates add `component.yaml`, inputs and plumbing for no gain.
- **GitLab-style `include:`.** It merges text, so the reader can't see what a file contributes. Groups add whole jobs under a name.
- **Other key names:** `jobs:` inside `jobs:` reads oddly; `include:` suggests text merging; `group:` already names a concurrency group; `file:` is close to a step's `files:`; `uses:` already means a component; `import:` suggests a module with exports.
- **A bare map of jobs in the file**, without `jobs:`. It's one indent shorter, but nothing else could ever go in the file.
- **Group files anywhere under `.hod/`.** Editors couldn't match the schema by path.
- **One file, one group.** No reason held up: names stay distinct, errors can be reported once, and blocking it only forces copies.
- **Globs in `from:`** (`./.hod/jobs/lint/*.yaml`). A run's jobs would then depend on what's in a folder, and the server would have to list folders at the commit. Can be added later.
- **Pairing matrix instances in `needs:`** (GitLab's `needs:parallel:matrix`), for now. Later, KIL-192.

## 7. Open

- **When to build:** before the alpha or after. It's a compiler change, fetching, and a small `hod logs` change. There are no database, protocol or UI changes, unless origin gets its own field (below).
- **Confirm the *(proposed)* rules:** `matrix:` on the entry, no templates in group files, and the limits.
- **Origin in the IR:** reuse `ir::JobTemplate` (`hod plan` prints "from <origin>" already, `plan.rs`), with its proto comment updated for groups, or rely on `Location.file` and add plan output. Decide while building. Reusing `JobTemplate` is the smaller change.

## 8. Building it

**Don't reuse `template::Job` as it is.** Several of its paths are template-only:
- `rename_grants` rejects every secret grant the template didn't declare (`compile/jobs.rs`, job and step `secrets:`), so every grant in a group file would fail;
- the `uses`/`with` errors say "templates don't nest";
- `j.template` and `j.inputs` get set.

Make the caller an enum (template or group), or split the template-only parts into their own type.

What exists to reuse (checked 2026-12-02):

- `crates/hod-pipeline/src/compile/template.rs`:
  - `template_names` records the jobs a template makes and their outputs. An empty or missing group must be its own error here, not the `names.is_empty()` fallback, which later gives a confusing "needs unknown job".
  - `expand_needs` turns `needs: [key]` into all of them;
  - `template_call` applies the caller's `needs`, `if` and `matrix` and compiles each job in the template's file (`in_file`, so diagnostics name it).
- `crates/hod-pipeline/src/compile/jobs.rs`, `job_with`:
  - maps inner `needs` to sibling names. Extend it so a group's siblings span all its files.
  - adds the caller's needs to each job and checks expressions with `Scope::Job(&needs, …)`. Reads through the entry's `needs:` already work: the DEPLOYER fixture in `tests/it/templates.rs` reads `jobs.plan.result` inside a template.
- `crates/hod-pipeline/src/compile/exprs.rs`: CEL declares only full names (`jobs.<need>.…`, and celcheck rewrites `jobs["x"]`). Add short-name declarations for siblings in group and template files, mapped to the full names.
- `crates/hod-pipeline/src/compile/keys.rs`: `CALLER_KEYS` and `JOB_KEYS`. Add `GROUP_KEYS` (`from`, `needs`, `if`, `matrix`).
- `crates/hod-pipeline/src/compile/component.rs`:
  - `component_refs`, `published_refs_with` and `uses_values` scan `uses:`. Add `group_refs(src)`, and scan the group files' `uses:` too.
  - Existing bug: `uses_values` reads only `jobs.*.uses` and `steps[].uses`, never `guards: [{uses}]`, so local guards aren't fetched on the server and published guards never get into `hod.lock` through `hod component update`. Fix it in the same scanner change (KIL-194).
- `crates/hod-pipeline/src/files.rs`: `FsFiles::read` returns `None` for a symlink, so group files go through `files::resolve`, as components do.
- `crates/hod-server/src/git/fetch.rs`, `components()`:
  - fetch the lock whenever any file uses a component;
  - queue group-file blobs, including symlink targets (`record()` queues only `*/component.yaml` today);
  - count against the limits.
- `crates/hod/src/components.rs`: `hod component update` keeps only the entries the pipeline uses, so it must see group files' components.
- `crates/hod/src/logs.rs`: job selection matches the job name or `matrix_of`; add the group.
- `crates/hod-pipeline/src/lib.rs`: `compile_with_files` and `Files` already pass the repository's files to the compiler, on the CLI and on the server.
- Already fine, nothing to change:
  - status contexts (`hod/test/unit (push)`; GitHub's `external_id` splits at the first `/`, before a UUID);
  - `path_name`;
  - the step cache key, which holds neither pipeline text nor the job name;
  - OIDC `sub`;
  - secret release rules;
  - fork PRs (group files come from the same commit);
  - `MAX_JOBS`, counted after expansion.

Steps, a commit each:

- [ ] **Compiler:**
  - `from:` (string or list), path rules and symlinks, the group file schema, `<group>/<job>` names;
  - sibling short names in `needs:` and CEL, inner and entry `needs`, `if`, `matrix`;
  - shared files checked once, duplicate names across a group's files, empty groups, `from:` with `uses:`, origin;
  - a unit test for each error message.
- [ ] **Templates:**
  - always `<key>/<job>`, and sibling short names in CEL;
  - update `components.md` section 9, the `JobTemplate` proto comment, the reference docs and the examples;
  - expected breakage: `tests/it/templates.rs` asserts a one-job template takes the key `lint`; the DEPLOYS fixture's `prod` and `staging` become `prod/deploy` and `staging/deploy`; plan snapshots with one-job templates. Accept these intended changes.
- [ ] **Fetch and lock:**
  - server fetch with limits, lock fetching and symlinks;
  - `hod component update` scanning group files and guards;
  - a server git test with a group file that uses a local component and a published one.
- [ ] **JSON Schema:**
  - a third branch on `from` in `pipeline.json` (it branches on `uses` today);
  - a group-file schema in `docs/content/public/schema/`;
  - `GROUP_KEYS` in the schema test (`tests/it/schema.rs`), `hod schema jobs` (`SchemaFile` has only `Pipeline`);
  - editors match `.hod/jobs/**/*.yaml`.
- [ ] **CLI:** `hod logs --job <group>`.
- [ ] **Docs:**
  - a `from:` section in `docs/content/reference/pipeline.md`;
  - "Splitting a pipeline" in `docs/content/start/first-pipeline.md`;
  - the `hod plan --expand` output.
- [ ] **Hod's own pipeline:** split `.hod/pipeline.yaml` into groups where it reads better (the nightly jobs, `dist`), as a real test.

Nits from the review, to handle while building:
- `hod logs --service` labels lines `job/service`, so `test/unit/postgres` reads ambiguously.
- An ANDed entry `if:` keeps the inner job's location, though part of it comes from `pipeline.yaml` (templates do the same).
- On macOS `FsFiles` matches paths case-insensitively and the server doesn't (as for components today).
