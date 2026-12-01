---
pageType: home
title: Hod
description: "Self-hosted, open-source CI/CD: typed pipelines, checked before they run, that run the same on your laptop as on the server."
hero:
  name: Hod
  text: CI/CD that runs the same on your laptop
  tagline: Self-hosted and open source. Pipelines are typed and checked before they run, and steps whose inputs didn't change are skipped.
  actions:
    - theme: brand
      text: Get started
      link: /start/
    - theme: alt
      text: Self-hosting
      link: /self-hosting/
features:
  - title: Run it locally
    details: hod local run runs your pipeline in Docker with the same engine as the server, uncommitted changes included.
  - title: Checked before it runs
    details: Conditions are CEL expressions, type-checked at compile time. hod validate reports a typo with its file:line:col before any job starts.
  - title: A step cache
    details: A step whose inputs didn't change is skipped and its files are restored, on your machine and on the server.
  - title: Explicit data flow
    details: Each job starts from a fresh copy of the repository. Only declared files and typed outputs pass between jobs.
  - title: Secrets and cloud identity
    details: Steps get only the secrets they are granted, masked in the log, and short-lived OIDC tokens for AWS, GCP, Azure or Vault.
  - title: Runners run anywhere
    details: A runner only calls out to the server, keeps its own identity, and never sees forge credentials.
---

A hod is the trough a builder carries bricks up the ladder in: Hod carries your code up to where it gets built.

```yaml
# .hod/pipeline.yaml
version: 0
on:
  push:
    branches: [main]
  pull_request: {}

jobs:
  test:
    image: node:22
    cache: [npm]                       # keep npm's downloads between runs
    steps:
      - run: npm ci && npm test
        cache:
          inputs: [package-lock.json, src/, test/]   # skipped when none of these changed

  build:
    needs: [test]
    if: event.type == "push"           # CEL, type-checked when the pipeline compiles
    image: node:22
    steps:
      - run: npm ci && npm run build
        files: [dist/]
```

## Feedback

The pipeline format is the thing that's hardest to change later, so this is the feedback we want most:

- what you tried to express and couldn't, or could only awkwardly;
- what you wrote, and what was confusing about it: an error message, a key's name, how CEL works;
- what you expected `hod local run` to do and what it did.

Open an issue with the **Pipeline format** template on [hod-ci/hod](https://github.com/hod-ci/hod/issues/new/choose). Pasting your pipeline helps most. Bugs in `hod` itself are welcome too.
