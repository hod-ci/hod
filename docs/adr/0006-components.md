# 0006. Components are the reuse mechanism

**Status:** Accepted · **Date:** 2026-11-18

## Context
Teams need to share steps and whole pipelines. GitHub actions are opaque, untyped and get the job's whole token. Prior art: Drone and Woodpecker plugins (container images with settings as env vars), GitLab CI/CD components (typed templates), Tekton bundles (OCI distribution), CircleCI orbs (registry, and a security incident vector).

## Decision
Kiln has **components** (not "actions"), in two kinds:
- **Step components:** an OCI image plus a typed `component.yaml` declaring inputs, outputs, needed secrets, network and identity, and whether the step is cacheable.
- **Template components:** YAML with typed inputs, expanded into the IR at compile time.

Both are published as OCI artifacts to any registry, pinned by digest in `kiln.lock`, and verified with Sigstore. Org policy limits allowed sources. Components reach forges only through Kiln's API. Delivery order: built-ins, then templates, then step components (starting with 20–30 first-party ones).

## Consequences
- Components are typed, least-privilege, cacheable when pure, and work offline and air-gapped.
- Templates keep everything visible in `kiln plan` and the UI.
- The ecosystem starts empty; first-party components and good tooling (`kiln component init`) are required.
- Pulling images for short steps is slow, so runners need aggressive image caching.
- macOS jobs can't run container components; components ship native binaries per platform for that.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 10.
