# 0003. Explicit environments; runner pools choose the executor

**Status:** Accepted · **Date:** 2026-11-18

## Context
GitHub's `runs-on: ubuntu-latest` gives jobs a huge, implicit VM whose contents change weekly. Workflows silently depend on it, and tools like `act` can never reproduce it locally. Kiln promises that `kiln run` on a laptop behaves like CI. Kiln also needs macOS and Windows jobs eventually, which can't all run as Linux containers.

## Decision
- Jobs declare `image:`. "Image" means the environment native to the platform: a Linux container, a Windows container, or a macOS VM image (Tart, distributed through OCI registries).
- Pipelines choose runners with `runs-on` labels and never name an executor.
- Runner pools, declared in the org config repo, set the executor: `container`, `kubernetes`, `microvm`, `vm` or `host`.
- The compiler checks that each image matches its pool's platform and executor.
- Pools may set a small, versioned default image. Org policy `require_image: true` makes `image:` mandatory.
- `host` is a fallback for machines without images: no `image:`, toolchains come from setup components, and the UI marks the run as not reproducible.

## Consequences
- Pinned images make CI and local runs identical.
- Platform teams can change infrastructure (for example Docker to Firecracker) without touching pipelines, and fork PRs are routed to untrusted pools centrally.
- macOS VM images are tens of GB and slow to boot, and Apple's license limits VMs per Mac. Windows images are large and tied to host versions.
- Teams must think about images up front, which GitHub users aren't used to. Setup components ([0005](0005-core-primitives-and-first-party-components.md)) ease this.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 4 and 5.
