# 0006. Components are the reuse mechanism

**Status:** Accepted · **Date:** 2026-11-18

## Context
Teams need to share steps and whole pipelines, and Kiln itself needs a way to ship toolchain setup, registry auth and similar features outside the core ([0005](0005-core-primitives-and-first-party-components.md)). GitHub actions are opaque, untyped and get the job's whole token. Prior art: Drone and Woodpecker plugins (container images with settings as env vars), GitLab CI/CD components (typed templates), Tekton bundles (OCI distribution), CircleCI orbs (registry, and a security incident vector).

## Decision
Kiln has **components** (not "actions"), in two kinds:
- **Step components:** an OCI image plus a typed `component.yaml` declaring inputs, outputs, needed secrets, network and identity, whether the step is cacheable, and an optional `post:` cleanup.
- **Template components:** YAML with typed inputs, expanded into the IR at compile time.

Both are published as OCI artifacts to any registry, pinned by digest in `kiln.lock`, and verified with Sigstore. Org policy limits allowed sources. Components reach forges only through Kiln's API.

Kiln maintains popular components and the data presets in a separate **`kiln-components`** repo, each versioned and released independently of Kiln.

The core provides components with: a job environment interface (export `PATH`, env vars and files to later steps), a cache interface, SARIF and JUnit reports, native execution on macOS and host executors, `post:` steps that always run, and compile-time checks of grants against `needs`.

Delivery order: core primitives and presets, then first-party setup and auth components, then templates, then third-party step components.

## Consequences
- Components are typed, least-privilege, cacheable when pure, and work offline and air-gapped.
- Templates keep everything visible in `kiln plan` and the UI.
- First-party components prove the format and give third parties real examples.
- Pulling images for short steps is slow, so runners need aggressive image caching.
- Setup components on macOS and host executors must run as native binaries in the job's own environment.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 7 and 10.
