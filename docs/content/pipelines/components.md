---
title: Components
description: "Reuse steps and whole jobs: step components and templates, local or published."
---

# Components

`uses:` runs a component: on a step, a step component; on a job, a template that expands into jobs when the pipeline compiles. A reference is a path in the repository (`./.hod/components/<name>`) or a published component (`hod/setup-go@v1`, `registry.example.com/ci/tool@2`), pinned in [`hod.lock`](../reference/lock.md) by `hod component update`.

## Step components

A step component takes its inputs in `with:` and declares its outputs, which a step with an `id:` reads as `steps.<id>.outputs.<name>`. It runs in a container of its own (`runs: container`, the default) or inside the job (`runs: job`), and declares the secrets and hosts it needs; the step must grant them, a secret of yours under the component's name with `secrets: [{name: MY_SECRET, as: ITS_NAME}]` ([Secrets for a component](secrets.md#secrets-for-a-component)).

A step component's `component.yaml`, which posts to a chat webhook:

```yaml file="<root>/examples/components/notify/component.yaml"
```

## Templates

A template is a `component.yaml` with `jobs:` and typed inputs. The job that uses one takes `uses`, `with`, `needs`, `if`, `matrix` and `secrets` (mapping the template's secret names to yours, such as `{registry: CRATES_TOKEN}`), and becomes the template's jobs, named `<job>/<template job>` even when there's only one. Inside the template, a job names its siblings by their short names, in `needs:` and in expressions (`jobs.build.outputs.version`). `hod plan --expand` shows every job they make.

A template for a Rust service:

```yaml file="<root>/examples/templates/rust-service/component.yaml"
```

## Writing one

`hod component init <dir>` writes a skeleton, and `hod component test <dir>` runs the examples in its `component.yaml`. Which published components a server allows, and how they are verified, is in [Components](../self-hosting/components.md) under Self-hosting.
