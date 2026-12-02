# 0022. A pipeline splits into job groups with `from:`

**Status:** Accepted, built 2026-12-03 · **Date:** 2026-12-02

## Context
A repository has one `.hod/pipeline.yaml`. The only way to split it is a template component, which is a function with typed inputs, not a place for a repository's own jobs. Real pipelines split often: uv's `ci.yml` calls 35 workflow files, 31 of them only once, holding up to 27 jobs each with their own `needs` and `if`. On GitHub each called file sees nothing of the caller, so uv passes `plan`, `sha` and refs into every one. Other tools split by merging YAML text (GitLab `include:`), by parameterised templates (Azure), or by putting wiring and bodies apart (CircleCI workflows, Tekton Pipeline and Task). Research and numbers: [job-groups.md](../job-groups.md).

## Decision
- **A pipeline job with `from:` is a group.** `from:` takes one path or a list, from the repository root, under `.hod/jobs/`. A file may be used by several groups.
- **A group file has one key, `jobs:`.** Its jobs take every job key except `from:` (groups don't nest).
- **The group entry sets only `from`, `needs`, `if` and `matrix`.** Its `needs:` and `if:` apply to every job in it. With a `matrix:`, an inner need waits for every instance of the needed job (pairing instances later, KIL-192).
- **Inside a group file, siblings have short names**, in `needs:` and in expressions (`jobs.unit.outputs.x`), and win over a top-level job with the same name. Templates get the same, which fixes their jobs being unable to read a sibling's outputs.
- **Jobs are always named `<group>/<job>`.** Template components change to the same rule, so a file growing from one job to two never renames a job or its status check.
- **No inputs.** A group is part of the same pipeline: it reads `event`, `vars` and the outputs of what it needs. Anything with arguments is a component.
- **Still one pipeline per repository**, one `on:`, and one run per event. Per-job `on:` and several pipelines per repository were rejected for now.

## Consequences
- Large pipelines split by purpose or by owner (CODEOWNERS per file) without plumbing values between files.
- `pipeline.yaml` shows the whole graph at a glance. Reading a job's steps takes a second file.
- The server and `hod component update` must find and fetch group files and the components they use, under a limit; the compiler needs a group case of its own rather than reusing the template path as is (its secret mapping would reject a group's grants).
- `hod logs --job <group>` shows the group's jobs. The run graph doesn't group them yet (KIL-193).
- Template job names change for one-job templates (`svc` becomes `svc/<job>`). Nothing is released yet, so no one has to migrate.
- Separate pipelines per repository (`.hod/pipelines/*.yaml`) and globs in `from:` can still be added later without breaking anything.
