# 0003. Explicit environments; runner pools choose the executor

**Status:** Accepted · **Date:** 2026-11-18

## Context
GitHub's `runs-on: ubuntu-latest` gives jobs a huge, implicit VM whose contents change weekly. Workflows silently depend on it, and tools like `act` can never reproduce it locally. Hod promises that `hod local run` on a laptop behaves like CI. Hod also needs macOS and Windows jobs eventually, which can't all run as Linux containers.

## Decision
- Jobs declare `image:`. "Image" means the environment native to the platform: a Linux container, a Windows container, or a macOS VM image (Tart, distributed through OCI registries).
- Pipelines choose runners with `runs-on` labels and never name an executor.
- Runner pools, declared in the org config repo, set the executor: `container`, `kubernetes`, `microvm`, `vm` or `host`.
- The compiler checks that each image matches its pool's platform and executor.
- Pools may set a small, versioned default image. Org policy `require_image: true` makes `image:` mandatory.
- `host` is a fallback for machines without images: no `image:`, toolchains come from setup components, and the UI marks the run as not reproducible.
- **Runners have a trust level, set by their registration token: `protected` or `unprotected`.** The server sends the jobs of protected runs, on the default branch or a tag and not a pull request (`hod_pipeline::event::is_protected`, stored as `jobs.protected` when the run is planned), only to protected runners, and every other job only to unprotected ones. There is no shared runner: a job never chooses, and a runner never claims, its trust (KIL-198). This is GitLab's protected runners made strict both ways (GitLab lets unprotected runners take protected jobs), and Buildkite's advice to keep untrusted pull requests out of clusters with production secrets.

## Consequences
- Pinned images make CI and local runs identical.
- Platform teams can change infrastructure (for example Docker to Firecracker) without touching pipelines, and pull requests are routed to unprotected runners centrally.
- Every install needs at least two runners, one of each trust, and for `docker: true` or host jobs from pull requests, the unprotected one on a machine of its own: two runners in containers on one Docker host share that host. The Compose quick start runs both on one machine with Docker allowed only on the protected one. Hod can't check how runners are deployed; it trusts the forge to protect the default branch and tags, too.
- macOS VM images are tens of GB and slow to boot, and Apple's license limits VMs per Mac. Windows images are large and tied to host versions.
- Teams must think about images up front, which GitHub users aren't used to. Setup components ([0005](0005-core-primitives.md)) ease this.

See [design/pipeline-format.md](../pipeline-format.md), sections 4 and 5.
